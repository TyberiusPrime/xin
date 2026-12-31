//! `xin lock adopt` (D-159): data the user supplies, taken as the output of a netbuild or an
//! impure job (D-197).
//!
//! Such a job is identified by its output (D-83), so its result needs no run: the data is
//! ingested, its identity written to `d/`, an execution record says where it came from
//! (`status: adopted`, never counted as a run that reproduces it), the claim names the
//! object, and the lock pins it for the job's recipe.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use xin_store::{
    ClaimOutcome, Ih, Ingested, LockFile, Oh, Pass, Passed, Report, Store, StoreError, Value,
};

use xin_sandbox::JobKind;

use crate::eval::{output_key, output_pin, output_pin_value};

#[derive(Debug, thiserror::Error)]
pub enum AdoptError {
    #[error(transparent)]
    Store(#[from] Passed<StoreError>),
    #[error(transparent)]
    Io(#[from] Passed<std::io::Error>),
    /// Its output is a directory (its script runs in it): a file can't be one.
    #[error(
        "{path}: not a directory: {} output is a directory, the one its script writes \
         into; put the data into one, with the names the job gives it",
        match kind { JobKind::Impure => "an impure job's", _ => "a netbuild's" }
    )]
    NotADirectory {
        path: std::path::PathBuf,
        kind: JobKind,
    },
    /// The store claims other outputs for the identity of `oh`: a damaged claim.
    #[error("{ih} names output {oh}, but its claim in the store names {canonical:?}")]
    Conflict {
        ih: Ih,
        oh: Oh,
        canonical: BTreeMap<String, Oh>,
    },
}

type Result<T, E = Report<AdoptError>> = std::result::Result<T, E>;

/// What the adopted data replaces.
pub enum Pin<'a> {
    /// The lock's pin for this recipe hash (none yet, or another output): it is pinned anew.
    Lock { lock: &'a mut LockFile, recipe: Ih },
    /// `drv.oh` in the graph: the program has to name the new output; the lock is left alone.
    Graph(Oh),
}

/// What [`adopt`] did.
#[derive(Debug)]
pub struct Adopted {
    /// The adopted data's object.
    pub oh: Oh,
    /// The job's identity with that output (D-83).
    pub ih: Ih,
    /// The output it replaces: the lock's pin before, or the graph's.
    pub previous: Option<Oh>,
    /// The recipe it is pinned for in the lock.
    pub recipe: Option<Ih>,
    /// How the data came into the store.
    pub how: Ingested,
    /// Whether its result was there already (adopted before, or a run gave the same data).
    pub claimed_before: bool,
}

/// Take the directory `src` as the output of `job`, a netbuild (D-159) or impure job, laid out as
/// the job would leave it (a file is refused: no such output is one): ingest it, write the identity
/// and an execution record, claim it, and pin it in the lock (`pin`; the caller saves the lock).
/// Pins nothing when the graph pins the job. Without `job`, its id isn't known: only the program's
/// reads built it.
pub fn adopt(
    store: &Store,
    kind: JobKind,
    job: Option<&str>,
    src: &Path,
    pin: Pin,
) -> Result<Adopted> {
    let start = jiff::Timestamp::now();
    let t0 = Instant::now();
    // Followed if a symlink, as the ingest does.
    if !fs_err::metadata(src).pass()?.is_dir() {
        Err(AdoptError::NotADirectory {
            path: src.to_owned(),
            kind,
        })?;
    }
    let (oh, how) = store.ingest(src).pass()?;
    let ih = store.put_recipe(&kind.identity(&oh)).pass()?;
    let (previous, recipe) = match &pin {
        Pin::Lock { lock, recipe } => (output_pin(lock, kind, recipe), Some(*recipe)),
        Pin::Graph(oh) => (Some(*oh), None),
    };
    let outputs: BTreeMap<String, Oh> = [("out".to_owned(), oh)].into();
    let claimed_before = store
        .lookup(&ih)
        .pass()?
        .is_some_and(|r| r.outputs == outputs);
    // Adopting what is already the result changes nothing: no record of another adoption.
    if !(claimed_before && previous == Some(oh)) {
        let source = std::path::absolute(src).unwrap_or_else(|_| src.to_owned());
        let host = fs_err::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let opt = |o: Option<Value>| o.unwrap_or(Value::Null);
        let record = Value::object([
            ("v", Value::Int(1)),
            ("ih", Value::id(ih)),
            ("kind", Value::str(kind.as_str())),
            ("job_id", opt(job.map(Value::str))),
            ("snapshot", Value::Null),
            ("check", Value::Null),
            ("start_ms", Value::Int(start.as_millisecond())),
            (
                "wall_ms",
                Value::Int(t0.elapsed().as_millis().min(i64::MAX as u128) as i64),
            ),
            ("status", Value::str("adopted")),
            // Where the data came from, as `xin job log` shows a run's detail.
            ("detail", Value::str(source.to_string_lossy())),
            ("host", Value::str(host.trim())),
            ("uid", Value::Int(i64::from(unsafe { libc::getuid() }))),
            ("xin", Value::str(env!("CARGO_PKG_VERSION"))),
            ("outputs", Value::object([("out", Value::id(oh))])),
            ("replaces", opt(previous.map(Value::id))),
            ("recipe", opt(recipe.map(Value::id))),
        ]);
        let rel = store.put_exec_record(&ih, &record).pass()?;
        // The IH is the output's hash: another claim under it can only name the same output.
        match store.claim(&ih, &outputs, Some(&rel)).pass()? {
            ClaimOutcome::New | ClaimOutcome::Same => {}
            ClaimOutcome::Conflict { canonical } => {
                Err(AdoptError::Conflict { ih, oh, canonical })?
            }
        }
    }
    if let Pin::Lock { lock, recipe } = pin {
        lock.pin(&output_key(kind, &recipe), output_pin_value(&oh), job);
    }
    Ok(Adopted {
        oh,
        ih,
        previous,
        recipe,
        how,
        claimed_before,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs_err as fs;

    fn records(store: &Store, ih: &Ih) -> Vec<BTreeMap<String, Value>> {
        store
            .exec_records(ih)
            .unwrap()
            .into_iter()
            .map(|(_, r)| match r {
                Value::Object(m) => m,
                _ => panic!("record"),
            })
            .collect()
    }

    #[test]
    fn adopted_data_is_the_netbuilds_result_and_pin() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
        let recipe = Value::str("some recipe").encode_with_id::<Ih>().1;
        let damaged = Value::str("damaged").encode_with_id::<Oh>().1;
        lock.pin(
            &output_key(JobKind::Netbuild, &recipe),
            output_pin_value(&damaged),
            Some("raw/a"),
        );
        let src = tmp.path().join("repaired");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.fq.gz"), "the right bytes").unwrap();

        let pin = Pin::Lock {
            lock: &mut lock,
            recipe,
        };
        let a = adopt(&store, JobKind::Netbuild, Some("raw/a"), &src, pin).unwrap();
        assert_eq!(a.previous, Some(damaged));
        assert!(!a.claimed_before);
        assert_eq!(a.ih, JobKind::Netbuild.ih(&a.oh));
        // The pin, the claim a build looks up, the identity in `d/`, the record.
        assert_eq!(output_pin(&lock, JobKind::Netbuild, &recipe), Some(a.oh));
        assert_eq!(
            lock.get(&output_key(JobKind::Netbuild, &recipe))
                .unwrap()
                .used_by,
            ["raw/a".to_owned()].into()
        );
        let real = store.lookup(&a.ih).unwrap().unwrap();
        assert_eq!(real.outputs, [("out".to_owned(), a.oh)].into());
        assert!(!real.conflicted);
        assert_eq!(
            store.recipe(&a.ih).unwrap(),
            Some(JobKind::Netbuild.identity(&a.oh))
        );
        assert!(store.object_path(&a.oh).join("a.fq.gz").is_file());
        let recs = records(&store, &a.ih);
        assert_eq!(recs.len(), 1);
        let r = &recs[0];
        assert_eq!(r["status"], Value::str("adopted"));
        assert_eq!(r["job_id"], Value::str("raw/a"));
        assert_eq!(r["detail"], Value::str(src.to_string_lossy()));
        assert_eq!(r["replaces"], Value::id(damaged));
        assert_eq!(r["recipe"], Value::id(recipe));

        // Again: nothing new to record.
        let pin = Pin::Lock {
            lock: &mut lock,
            recipe,
        };
        let again = adopt(&store, JobKind::Netbuild, Some("raw/a"), &src, pin).unwrap();
        assert_eq!((again.oh, again.previous), (a.oh, Some(a.oh)));
        assert!(again.claimed_before);
        assert_eq!(records(&store, &a.ih).len(), 1);
    }

    #[test]
    fn a_netbuild_the_graph_pins_keeps_the_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        let src = tmp.path().join("repaired");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.fq.gz"), "the right bytes").unwrap();
        let damaged = Value::str("damaged").encode_with_id::<Oh>().1;
        let a = adopt(
            &store,
            JobKind::Netbuild,
            Some("raw/a"),
            &src,
            Pin::Graph(damaged),
        )
        .unwrap();
        assert_eq!(a.previous, Some(damaged));
        assert!(store.lookup(&a.ih).unwrap().is_some());
        assert_eq!(records(&store, &a.ih)[0]["recipe"], Value::Null);
    }

    #[test]
    fn a_file_is_no_netbuilds_output() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        let src = tmp.path().join("a.fq.gz");
        fs::write(&src, "the right bytes").unwrap();
        let damaged = Value::str("damaged").encode_with_id::<Oh>().1;
        let e = adopt(
            &store,
            JobKind::Netbuild,
            Some("raw/a"),
            &src,
            Pin::Graph(damaged),
        )
        .unwrap_err();
        assert!(matches!(
            e.current_context(),
            AdoptError::NotADirectory { .. }
        ));
        // Nothing came into the store.
        assert!(
            store
                .exec_records(&JobKind::Netbuild.ih(&damaged))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fs::read_dir(store.root().join("r")).map_or(0, |d| d.count()),
            0
        );
    }
}
