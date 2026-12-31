//! Snapshots and history (§4.7, D-38): content-addressed snapshot records in `s/`,
//! `refs/HEAD`, one file per history entry in `refs/history/`, bookmarks in
//! `refs/bookmarks/`. Pointers are written to the lease's tmp and renamed into place
//! (the last writer wins, which is right for a pointer). A clone (D-68) has its own HEAD
//! and history in `refs/worktrees/<id>/`; bookmarks are shared.

use std::io;
use std::path::{Path, PathBuf};

use fs_err as fs;
use fs_err::os::unix::fs::OpenOptionsExt;

use crate::canon::Value;
use crate::hash::{Digest, Oh, Snap};
use crate::place::{Opts, place_atomically_overwrite, sibling_tmp};
use crate::report::{Pass, Report, passed};
use crate::seal::ScanSpec;
use crate::store::{Result, Store, StoreError, random_hex};

/// A clone's id file, next to the store path it opens (`<clone>/.xin/worktree`, D-68).
pub const WORKTREE_FILE: &str = "worktree";

/// The clone a store path belongs to (D-68): the id in `worktree` next to `<dir>/.xin/store`,
/// read from the path as given (not where a symlinked store leads).
pub(crate) fn worktree_of(store: &Path) -> Result<Option<String>> {
    let Some(xin) = store
        .parent()
        .filter(|_| store.file_name().is_some_and(|n| n == "store"))
    else {
        return Ok(None);
    };
    match fs::read_to_string(xin.join(WORKTREE_FILE)) {
        Ok(s) => {
            let id = s.trim().to_owned();
            check_worktree(&id)?;
            Ok(Some(id))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(passed(e)),
    }
}

fn check_worktree(id: &str) -> Result<()> {
    if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Report::new(StoreError::Invalid(format!(
            "bad worktree id {id:?} (16 hex digits)"
        ))));
    }
    Ok(())
}

/// A clone that uses this store (D-68).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktree {
    pub id: String,
    /// Where it was last built from; `None` if not recorded.
    pub root: Option<PathBuf>,
}

/// The journal of a snapshot being built (D-170): one line per job as it settles, `{"job":
/// <id>, "entry": <its entry, as in the result>}` in canonical JSON (a line each, so a write
/// appends a whole line and a reader can take a file still being written).
pub struct Journal {
    file: fs::File,
}

impl Journal {
    /// `job` settled: its entry, as the snapshot's result will have it.
    pub fn record(&mut self, job: &str, entry: &Value) -> Result<()> {
        let mut line = Value::object([("job", Value::str(job)), ("entry", entry.clone())]).encode();
        line.push(b'\n');
        // One write per line: with O_APPEND it lands whole.
        io::Write::write_all(&mut self.file, &line).pass()
    }
}

/// One entry of the history: when, and which snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    /// Unix milliseconds.
    pub time_ms: i64,
    pub snap: Snap,
}

impl Store {
    /// Store a single-file object with these bytes (e.g. the graph or the lock file as
    /// configuration objects, §4.7a). Returns its OH.
    pub fn put_bytes_object(&self, bytes: &[u8]) -> Result<Oh> {
        let st = self.stage()?;
        fs::write(st.payload(), bytes).pass()?;
        Ok(self.commit(&st, &ScanSpec::default())?.oh)
    }

    fn snapshot_path(&self, snap: &Snap) -> PathBuf {
        self.root()
            .join("s")
            .join(format!("{}.json", snap.digest.sharded_path()))
    }

    /// Store a snapshot record; returns its `snap_` id.
    pub fn put_snapshot(&self, v: &Value) -> Result<Snap> {
        let (bytes, id) = v.encode_with_id::<Snap>();
        self.put_immutable(&self.snapshot_path(&id), &bytes)?;
        Ok(id)
    }

    /// A snapshot as it was recorded when its graph arrived (D-53), without its result.
    pub fn snapshot_record(&self, snap: &Snap) -> Result<Value> {
        Value::decode_canonical(&fs::read(self.snapshot_path(snap)).pass()?).pass()
    }

    fn result_path(&self, snap: &Snap) -> PathBuf {
        self.root()
            .join("s")
            .join(format!("{}.result.json", snap.digest.sharded_path()))
    }

    /// Record what happened to a snapshot's jobs (D-53), once: `jobs` and `config_after`.
    /// Its journal (D-170) has served its purpose then: it is removed.
    pub fn put_snapshot_result(&self, snap: &Snap, result: &Value) -> Result<()> {
        self.put_immutable(&self.result_path(snap), &result.pretty())?;
        match fs::remove_file(self.journal_path(snap)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(passed(e)),
            _ => Ok(()),
        }
    }

    pub(crate) fn journal_path(&self, snap: &Snap) -> PathBuf {
        self.root()
            .join("s")
            .join(format!("{}.journal", snap.digest.sharded_path()))
    }

    /// Start the journal of a snapshot being built (D-170): each job's entry as it settles,
    /// so what a build has done so far can be read while it runs (or after it was killed).
    pub fn snapshot_journal(&self, snap: &Snap) -> Result<Journal> {
        self.lease()?;
        let path = self.journal_path(snap);
        self.ensure_dirs(path.parent().expect("journal path"))?;
        // Kept open: the file is created read-only, as the store's other records are.
        let file = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(self.header().read.file_mode())
            .open(&path)
            .pass()?;
        Ok(Journal { file })
    }

    /// What a snapshot's journal (D-170) says so far: job id → its entry, the last one written
    /// for each. `None`: it has none (its result is written, or it never had one).
    pub fn snapshot_journal_entries(&self, snap: &Snap) -> Result<Option<Vec<(String, Value)>>> {
        let bytes = match fs::read(self.journal_path(snap)) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(passed(e)),
        };
        let mut order = Vec::new();
        let mut entries: std::collections::BTreeMap<String, Value> = Default::default();
        // A line cut short (xin was killed while writing it) is left out.
        for line in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let Ok(Value::Object(mut m)) = Value::decode_lenient(line) else {
                continue;
            };
            let (Some(Value::Str(id)), Some(entry)) = (m.remove("job"), m.remove("entry")) else {
                continue;
            };
            if entries.insert(id.clone(), entry).is_none() {
                order.push(id);
            }
        }
        Ok(Some(
            order
                .into_iter()
                .map(|id| {
                    let e = entries.remove(&id).expect("recorded");
                    (id, e)
                })
                .collect(),
        ))
    }

    /// What happened to a snapshot's jobs; `None` while it runs or if it was interrupted.
    pub fn snapshot_result(&self, snap: &Snap) -> Result<Option<Value>> {
        match fs::read(self.result_path(snap)) {
            Ok(b) => Ok(Some(Value::decode_lenient(&b).pass()?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(passed(e)),
        }
    }

    /// A snapshot with its result merged in (D-53): `jobs` and `config_after` from the
    /// result, and `finished` (false: running, or interrupted; then `jobs` is empty).
    pub fn snapshot(&self, snap: &Snap) -> Result<Value> {
        let Value::Object(mut m) = self.snapshot_record(snap)? else {
            return Err(Report::new(StoreError::Invalid(format!(
                "{snap}: not an object"
            ))));
        };
        let result = match self.snapshot_result(snap)? {
            Some(Value::Object(r)) => Some(r),
            Some(_) => {
                return Err(Report::new(StoreError::Invalid(format!(
                    "{snap}: its result is not an object"
                ))));
            }
            None => None,
        };
        m.insert("finished".into(), Value::Bool(result.is_some()));
        let mut r = result.unwrap_or_default();
        for k in ["jobs", "config_after", "end_ms"] {
            let empty = if k == "jobs" {
                Value::object::<&str>([])
            } else {
                Value::Null
            };
            m.insert(k.into(), r.remove(k).unwrap_or(empty));
        }
        // The result view the build assembled (D-60), when it had one.
        // So are the locks of nested projects (D-205), if it had any.
        for k in ["view", "nested_locks"] {
            if let Some(v) = r.remove(k) {
                m.insert(k.into(), v);
            }
        }
        Ok(Value::Object(m))
    }

    /// The clone this store was opened from (D-68); `None`: the project itself.
    pub fn worktree(&self) -> Option<&str> {
        self.worktree.as_deref()
    }

    /// Where a working directory's HEAD and history live, relative to `refs/`.
    fn wt_refs(wt: Option<&str>) -> PathBuf {
        wt.map_or_else(PathBuf::new, |id| Path::new("worktrees").join(id))
    }

    /// Make a new clone id (D-68) and record its root. The caller writes the id to
    /// `<clone>/.xin/worktree`.
    pub fn new_worktree(&self, root: &Path) -> Result<String> {
        let id = random_hex(8);
        self.write_worktree_root(&id, root)?;
        Ok(id)
    }

    /// Record where our clone lives (D-68), so GC finds its result links. Only for a clone.
    pub fn refresh_worktree_root(&self, root: &Path) -> Result<()> {
        match &self.worktree {
            Some(id) => self.write_worktree_root(id, root),
            None => Ok(()),
        }
    }

    fn write_worktree_root(&self, id: &str, root: &Path) -> Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let path = self.root().join("refs/worktrees").join(id).join("root");
        if fs::read(&path).ok().as_deref() == Some(root.as_os_str().as_bytes()) {
            return Ok(());
        }
        self.ensure_dirs(path.parent().expect("has a parent"))?;
        let bytes = root.as_os_str().as_bytes();
        place_atomically_overwrite(&sibling_tmp(&path), &path, bytes, Opts::mode(0o640)).pass()
    }

    /// The clones that use this store (D-68), by id.
    pub fn worktrees(&self) -> Result<Vec<Worktree>> {
        use std::os::unix::ffi::OsStringExt;
        let mut out = Vec::new();
        let it = match fs::read_dir(self.root().join("refs/worktrees")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(passed(e)),
        };
        for e in it {
            let e = e.pass()?;
            let id = e.file_name().to_string_lossy().into_owned();
            if check_worktree(&id).is_err() {
                continue;
            }
            let root = fs::read(e.path().join("root"))
                .ok()
                .map(|b| PathBuf::from(std::ffi::OsString::from_vec(b)));
            out.push(Worktree { id, root });
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    /// Record `snap` as the newest state of our working directory: a history entry, then
    /// HEAD.
    pub fn advance_head(&self, snap: &Snap) -> Result<HistoryEntry> {
        let time_ms = jiff::Timestamp::now().as_millisecond();
        let refs = Self::wt_refs(self.worktree());
        let entry = self
            .root()
            .join("refs")
            .join(&refs)
            .join("history")
            .join(format!("{time_ms:015}-{}", snap.digest.to_hex()));
        self.put_immutable(&entry, b"")?;
        self.set_ref(&refs.join("HEAD"), snap)?;
        Ok(HistoryEntry {
            time_ms,
            snap: *snap,
        })
    }

    /// Record `entry` (a snapshot made elsewhere, at its time) as our newest state: a history
    /// entry, then HEAD.
    pub(crate) fn adopt_head(&self, entry: &HistoryEntry) -> Result<()> {
        let refs = Self::wt_refs(self.worktree());
        let path = self
            .root()
            .join("refs")
            .join(&refs)
            .join("history")
            .join(format!(
                "{:015}-{}",
                entry.time_ms,
                entry.snap.digest.to_hex()
            ));
        self.put_immutable(&path, b"")?;
        self.set_ref(&refs.join("HEAD"), &entry.snap)
    }

    /// Our working directory's HEAD.
    pub fn head(&self) -> Result<Option<Snap>> {
        self.head_of(self.worktree())
    }

    /// The HEAD of a working directory: the project (`None`) or a clone (D-68).
    pub fn head_of(&self, wt: Option<&str>) -> Result<Option<Snap>> {
        self.get_ref(&Self::wt_refs(wt).join("HEAD"))
    }

    /// Our working directory's history, oldest first.
    pub fn history(&self) -> Result<Vec<HistoryEntry>> {
        self.history_of(self.worktree())
    }

    /// The histories of all working directories together (the project's and its clones',
    /// D-68), oldest first: for finding a snapshot by hash, wherever it was built.
    pub fn all_history(&self) -> Result<Vec<HistoryEntry>> {
        let mut out = self.history_of(None)?;
        for wt in self.worktrees()? {
            out.extend(self.history_of(Some(&wt.id))?);
        }
        out.sort_by_key(|e| (e.time_ms, e.snap));
        Ok(out)
    }

    /// The history of a working directory (see [`Store::head_of`]), oldest first.
    pub fn history_of(&self, wt: Option<&str>) -> Result<Vec<HistoryEntry>> {
        let dir = self
            .root()
            .join("refs")
            .join(Self::wt_refs(wt))
            .join("history");
        let mut out = Vec::new();
        let it = match fs::read_dir(&dir) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(passed(e)),
        };
        for e in it {
            let name = e.pass()?.file_name().to_string_lossy().into_owned();
            let parsed = name
                .split_once('-')
                .and_then(|(t, h)| Some((t.parse::<i64>().ok()?, Digest::from_hex(h).ok()?)));
            if let Some((time_ms, d)) = parsed {
                out.push(HistoryEntry {
                    time_ms,
                    snap: Snap::new(d),
                });
            }
        }
        out.sort_by_key(|e| (e.time_ms, e.snap));
        Ok(out)
    }

    pub fn set_bookmark(&self, name: &str, snap: &Snap) -> Result<()> {
        check_bookmark(name)?;
        if name == "HEAD" {
            return Err(Report::new(StoreError::Invalid(
                "no bookmark can be called HEAD: HEAD is the latest snapshot".into(),
            )));
        }
        self.set_ref(&Path::new("bookmarks").join(name), snap)
    }

    pub fn bookmark(&self, name: &str) -> Result<Option<Snap>> {
        check_bookmark(name)?;
        self.get_ref(&Path::new("bookmarks").join(name))
    }

    /// When the bookmark was set or last moved (Unix milliseconds): its ref file's mtime.
    pub fn bookmark_time_ms(&self, name: &str) -> Result<Option<i64>> {
        check_bookmark(name)?;
        match fs::metadata(self.root().join("refs/bookmarks").join(name)) {
            Ok(m) => Ok(jiff::Timestamp::try_from(m.modified().pass()?)
                .ok()
                .map(|t| t.as_millisecond())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(passed(e)),
        }
    }

    pub fn delete_bookmark(&self, name: &str) -> Result<bool> {
        check_bookmark(name)?;
        match fs::remove_file(self.root().join("refs/bookmarks").join(name)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(passed(e)),
        }
    }

    /// All bookmarks, by name. One that can't be read is an error: a GC or prune that didn't
    /// know of it would remove what it names.
    pub fn bookmarks(&self) -> Result<Vec<(String, Snap)>> {
        let mut out = Vec::new();
        let it = match fs::read_dir(self.root().join("refs/bookmarks")) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(passed(e)),
        };
        for e in it {
            let name = e.pass()?.file_name().to_string_lossy().into_owned();
            // Not a bookmark: what an interrupted write left (`.<name>…`).
            if check_bookmark(&name).is_err() {
                continue;
            }
            if let Some(id) = self.bookmark(&name)? {
                out.push((name, id));
            }
        }
        out.sort();
        Ok(out)
    }

    /// Write a reproducibility check's session record (D-93), `refs/checks/<ms, 15
    /// digits>-<session>.json`, pretty: once when it starts, again when it is done.
    pub fn write_check_session(&self, time_ms: i64, session: &str, record: &Value) -> Result<()> {
        let dir = self.root().join("refs/checks");
        self.ensure_dirs(&dir)?;
        let path = dir.join(format!("{time_ms:015}-{session}.json"));
        let opts = Opts::mode(0o640);
        place_atomically_overwrite(&sibling_tmp(&path), &path, &record.pretty(), opts).pass()
    }

    /// The check sessions (D-93), oldest first: their session id and record.
    pub fn check_sessions(&self) -> Result<Vec<(String, Value)>> {
        let dir = self.root().join("refs/checks");
        let mut names: Vec<String> = match fs::read_dir(&dir) {
            Ok(it) => it
                .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
                .collect::<io::Result<_>>()
                .pass()?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(passed(e)),
        };
        names.retain(|n| !n.starts_with('.') && n.ends_with(".json"));
        names.sort();
        let mut out = vec![];
        for n in names {
            let session = n
                .trim_end_matches(".json")
                .split_once('-')
                .map_or("", |(_, s)| s)
                .to_owned();
            out.push((
                session,
                Value::decode_lenient(&fs::read(dir.join(&n)).pass()?).pass()?,
            ));
        }
        Ok(out)
    }

    fn set_ref(&self, rel: &Path, snap: &Snap) -> Result<()> {
        let path = self.root().join("refs").join(rel);
        let parent = path.parent().expect("ref has a parent");
        self.ensure_dirs(parent)?;
        let opts = Opts::mode(0o640);
        place_atomically_overwrite(&sibling_tmp(&path), &path, &format!("{snap}\n"), opts).pass()
    }

    fn get_ref(&self, rel: &Path) -> Result<Option<Snap>> {
        let path = self.root().join("refs").join(rel);
        match fs::read_to_string(&path) {
            Ok(s) => match Snap::parse(s.trim()) {
                Ok(snap) => Ok(Some(snap)),
                Err(e) => Err(Report::new(StoreError::Corrupt {
                    path,
                    why: e.to_string(),
                })),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(passed(e)),
        }
    }
}

/// `YYYY-MM-DD HH:MM:SS` (UTC) from Unix milliseconds; the raw number if it is out of
/// jiff's range.
pub fn utc(ms: i64) -> String {
    match jiff::Timestamp::from_millisecond(ms) {
        Ok(t) => t.strftime("%Y-%m-%d %H:%M:%S").to_string(),
        Err(_) => format!("@{ms}ms"),
    }
}

fn check_bookmark(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b));
    if ok {
        Ok(())
    } else {
        Err(Report::new(StoreError::Invalid(format!(
            "invalid bookmark name {name:?} ([A-Za-z0-9._+-]+)"
        ))))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn utc_dates() {
        assert_eq!(super::utc(0), "1970-01-01 00:00:00");
        assert_eq!(super::utc(315_532_800_000), "1980-01-01 00:00:00");
        assert_eq!(super::utc(1_796_396_803_000), "2026-12-04 15:06:43");
    }

    /// D-170: the journal gives the last entry per job, skips a line cut short, and goes
    /// when the result is written.
    #[test]
    fn a_journal_until_the_result() {
        use crate::{Store, Value};
        use fs_err as fs;
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        let snap = store
            .put_snapshot(&Value::object([("v", Value::Int(2))]))
            .unwrap();
        assert_eq!(store.snapshot_journal_entries(&snap).unwrap(), None);
        let entry = |st: &str| Value::object([("state", Value::str(st))]);
        let mut j = store.snapshot_journal(&snap).unwrap();
        j.record("a", &entry("failed")).unwrap();
        j.record("b", &entry("built")).unwrap();
        j.record("a", &entry("built")).unwrap();
        drop(j);
        let path = store.journal_path(&snap);
        // Written by hand: the journal is read-only once its writer is gone.
        let mut bytes = fs::read(&path).unwrap();
        bytes.extend_from_slice(b"{\"job\": \"c\", \"en");
        fs::remove_file(&path).unwrap();
        fs::write(&path, bytes).unwrap();
        let got = store.snapshot_journal_entries(&snap).unwrap().unwrap();
        assert_eq!(
            got,
            vec![
                ("a".to_owned(), entry("built")),
                ("b".to_owned(), entry("built"))
            ]
        );
        store
            .put_snapshot_result(&snap, &Value::object([("jobs", Value::object::<&str>([]))]))
            .unwrap();
        assert!(!path.exists());
        assert_eq!(store.snapshot_journal_entries(&snap).unwrap(), None);
    }
}
