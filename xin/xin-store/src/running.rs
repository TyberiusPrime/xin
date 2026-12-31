//! Runs of impure jobs (D-197): at most one per recipe in a store, whichever process it is of.

use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

use fs_err as fs;

use crate::store::{flock, is_at};
use crate::{Ih, Pass, Report, Store, StoreError, Value, passed};

type Result<T, E = Report<StoreError>> = std::result::Result<T, E>;

/// Our run of a recipe, until it is dropped: `cache/running/<recipe hash>.json`, under an
/// exclusive `flock`, which the kernel releases if the process dies.
#[derive(Debug)]
pub struct Alone {
    path: PathBuf,
    _lock: fs::File,
}

impl Drop for Alone {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// A run going on, of this or another process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    /// The recipe's hash.
    pub recipe: Ih,
    pub job: String,
    pub pid: i64,
    pub start_ms: i64,
}

impl Store {
    fn running_dir(&self) -> PathBuf {
        self.root().join("cache/running")
    }

    /// Start a run of `recipe` as job `job`; or the one that is going on.
    pub fn run_alone(&self, recipe: &Ih, job: &str) -> Result<std::result::Result<Alone, Running>> {
        let dir = self.running_dir();
        self.ensure_dir(&self.root().join("cache"))?;
        self.ensure_dir(&dir)?;
        let path = dir.join(format!("{}.json", recipe.digest.to_hex()));
        let mut tries = 0;
        loop {
            let mut f = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .pass()?;
            if !flock(&f, &path, libc::LOCK_EX | libc::LOCK_NB).pass()? {
                // [`Store::running`] holds it for a moment as it looks.
                tries += 1;
                if tries < 5 {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                return Ok(Err(read(&path, *recipe)?));
            }
            // The one before removed it as we opened it.
            if !is_at(&f, &path).pass()? {
                continue;
            }
            let about = Value::object([
                ("job", Value::str(job)),
                ("pid", Value::Int(i64::from(std::process::id()))),
                (
                    "start_ms",
                    Value::Int(jiff::Timestamp::now().as_millisecond()),
                ),
            ]);
            f.set_len(0).pass()?;
            f.write_all(&about.pretty()).pass()?;
            return Ok(Ok(Alone { path, _lock: f }));
        }
    }

    /// The runs going on now, by when they started.
    pub fn running(&self) -> Result<Vec<Running>> {
        let entries = match fs::read_dir(self.running_dir()) {
            Ok(it) => it,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(passed(e)),
        };
        let mut found = Vec::new();
        for e in entries {
            let path = e.pass()?.path();
            let recipe = path
                .file_stem()
                .and_then(|n| Ih::parse(&format!("ih_{}", n.to_string_lossy())).ok());
            let (Some(recipe), Ok(f)) = (recipe, fs::File::open(&path)) else {
                continue;
            };
            // One we could lock is of a process that died.
            if !flock(&f, &path, libc::LOCK_SH | libc::LOCK_NB).pass()? {
                found.push(read(&path, recipe)?);
            }
        }
        found.sort_by_key(|r| r.start_ms);
        Ok(found)
    }
}

/// What the file of a run says; little, if it is just being written or gone again.
fn read(path: &std::path::Path, recipe: Ih) -> Result<Running> {
    let text = match fs::read(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(passed(e)),
    };
    let about = match Value::decode_lenient(&text) {
        Ok(Value::Object(m)) => m,
        _ => Default::default(),
    };
    let int = |k: &str| match about.get(k) {
        Some(Value::Int(i)) => *i,
        _ => 0,
    };
    Ok(Running {
        recipe,
        job: match about.get("job") {
            Some(Value::Str(s)) => s.clone(),
            _ => String::new(),
        },
        pid: int("pid"),
        start_ms: int("start_ms"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Digest;

    #[test]
    fn a_recipe_runs_once_at_a_time() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        let (a, b) = (Ih::new(Digest::of(b"a")), Ih::new(Digest::of(b"b")));
        assert_eq!(s.running().unwrap(), []);
        let first = s.run_alone(&a, "gpu/a").unwrap().unwrap();
        let other = s.run_alone(&b, "gpu/b").unwrap().unwrap();
        let going = s.run_alone(&a, "again").unwrap().unwrap_err();
        assert_eq!((going.recipe, going.job.as_str()), (a, "gpu/a"));
        assert_eq!(going.pid, i64::from(std::process::id()));
        let jobs = || -> Vec<String> { s.running().unwrap().into_iter().map(|r| r.job).collect() };
        assert_eq!(jobs().len(), 2);
        drop(other);
        assert_eq!(jobs(), ["gpu/a"]);
        drop(first);
        assert!(s.running().unwrap().is_empty());

        // Left by a process that died: no run, and no hindrance.
        let left = s.running_dir().join(format!("{}.json", a.digest.to_hex()));
        fs::write(
            &left,
            r#"{"job": "a long name that is longer than the next", "pid": 1}"#,
        )
        .unwrap();
        assert!(s.running().unwrap().is_empty());
        let _mine = s.run_alone(&a, "a").unwrap().unwrap();
        assert_eq!(jobs(), ["a"]);
    }
}
