//! `xin lock list|show|update|adopt` (D-23): the lock file's pins (TOFU); `adopt` takes
//! data as a netbuild's output (D-159).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;
use clap_complete::engine::ArgValueCompleter;
use fs_err as fs;
use xin_graph::adopt::{Pin, adopt_netbuild};
use xin_graph::{Node, shell_word};
use xin_store::{Ih, Ingested, Lock, LockEntry, LockFile, Pass, Store, Value};

use crate::context::{Ctx, LOCK};
use crate::format::short;
use crate::snapshot::parse_id;
use crate::suggest::did_you_mean;
use crate::{Res, complete, err};

#[derive(Subcommand)]
pub(crate) enum LockCmd {
    /// List the pins.
    List {
        #[arg(long, default_value = "xin.lock")]
        lock: PathBuf,
    },
    /// Show the pins used by a job.
    Show {
        /// The job id.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        #[arg(long, default_value = "xin.lock")]
        lock: PathBuf,
    },
    /// Forget the pins used by these jobs (or `--all`), to refresh them.
    ///
    /// The next build fetches or evaluates and pins again.
    #[command(group(clap::ArgGroup::new("which").required(true).args(["jobs", "all"])))]
    Update {
        /// Job ids whose pins to forget.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        jobs: Vec<String>,
        /// Forget every pin instead.
        #[arg(long)]
        all: bool,
        #[arg(long, default_value = "xin.lock")]
        lock: PathBuf,
    },
    /// Take a directory as a netbuild's output, in place of what it downloaded.
    ///
    /// For data a source served damaged and that you repaired yourself, while the source can't
    /// give it again. The directory holds the output as the netbuild would have left it, file
    /// names included (`xin job show <job>` names the old output, to compare). The data is copied into the store (a reflink where the file system can),
    /// becomes the netbuild's result and its pin in the lock, without running it. The next
    /// build uses it, and builds again what used the old output. Its runs say `adopted` and
    /// where the data came from (`xin job log`); `xin check` still runs the netbuild against
    /// the pin. A netbuild the program pins (`oh=`) gets its result here, and the program the
    /// new `oh=`.
    Adopt {
        /// The netbuild's job id.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        /// A directory: the output as the netbuild would have left it, with the same file
        /// names (its script writes into its output directory). A single file is refused: put
        /// it into a directory under the name the netbuild gives it.
        path: PathBuf,
    },
}

/// `xin lock …`.
pub(crate) fn run(cx: &Ctx, cmd: LockCmd) -> Res<ExitCode> {
    let lock = match &cmd {
        LockCmd::Adopt { job, path } => return adopt(cx, job, path),
        LockCmd::List { lock } | LockCmd::Show { lock, .. } | LockCmd::Update { lock, .. } => lock,
    };
    let elsewhere = match &cmd {
        LockCmd::Show { job, .. } => home(lock, job).0 != *lock,
        LockCmd::Update { jobs, .. } => jobs.iter().any(|j| home(lock, j).0 != *lock),
        _ => false,
    };
    if !elsewhere && !lock.exists() {
        return Err(err!(
            "{}: no lock file here; a build writes it when it pins a download or a Nix flake",
            lock.display()
        ));
    }
    match cmd {
        LockCmd::List { lock } => {
            let l = LockFile::load(&lock).pass()?;
            for (_, e) in l.entries() {
                print_entry(e);
            }
        }
        LockCmd::Show { job, lock } => {
            let (lock, theirs) = home(&lock, &job);
            let l = LockFile::load(&lock).pass()?;
            let mut found = false;
            for (_, e) in l.entries().filter(|(_, e)| e.used_by.contains(&theirs)) {
                print_entry(e);
                found = true;
            }
            if !found {
                return Err(err!("{}", not_found(&l, &job)));
            }
        }
        LockCmd::Update { jobs, all, lock } => {
            let mut by_lock: BTreeMap<PathBuf, Vec<(&String, String)>> = BTreeMap::new();
            for j in &jobs {
                let (at, theirs) = home(&lock, j);
                by_lock.entry(at).or_default().push((j, theirs));
            }
            if all {
                by_lock.entry(lock.clone()).or_default();
            }
            let (mut n, mut missing) = (0, 0);
            for (at, jobs) in by_lock {
                let mut l = LockFile::load(&at).pass()?;
                // Said before anything is removed: jobs may share a pin, which goes with the first.
                for (j, theirs) in &jobs {
                    if !l.entries().any(|(_, e)| e.used_by.contains(theirs)) {
                        eprintln!("xin: {}", not_found(&l, j));
                        missing += 1;
                    }
                }
                let gone: usize = if all && at == lock {
                    l.unpin_all()
                } else {
                    jobs.iter().map(|(_, theirs)| l.unpin_job(theirs)).sum()
                };
                if gone > 0 {
                    l.save().pass()?;
                }
                n += gone;
            }
            if n > 0 {
                println!("removed {n} pin(s); the next build pins again");
            }
            if n == 0 && missing == 0 {
                println!("no pins to remove");
            }
            if missing > 0 {
                return Ok(ExitCode::FAILURE);
            }
        }
        LockCmd::Adopt { .. } => unreachable!("handled above"),
    }
    Ok(ExitCode::SUCCESS)
}

/// The lock with the pins of `job`, and its id there: those of a nested project's jobs are in its
/// own (D-205), says the graph next to `lock`.
fn home(lock: &Path, job: &str) -> (PathBuf, String) {
    let root = lock.parent().unwrap_or(Path::new(""));
    let graph = fs::read_to_string(root.join("xin.json")).ok();
    match graph
        .and_then(|text| xin_graph::parse(&text).ok())
        .and_then(|g| g.nested.get(job).cloned())
    {
        Some(n) => (root.join(n.project).join(LOCK), n.job),
        None => (lock.to_owned(), job.to_owned()),
    }
}

/// `xin lock adopt <job> <path>` (D-159).
fn adopt(cx: &Ctx, job: &str, path: &Path) -> Res<ExitCode> {
    let project = cx.project()?;
    let q = shell_word(job);
    let b = match project.graph.nodes.get(job) {
        Some(Node::Build(b)) if b.net => b,
        Some(Node::Fetch { .. }) => {
            return Err(err!(
                "{job} is a fetch: adopting is only implemented for netbuilds so far"
            ));
        }
        Some(_) => {
            return Err(err!(
                "{job} is not a netbuild: only a netbuild's output can be adopted"
            ));
        }
        None => {
            return Err(err!(
                "{job} is not a job of the graph{}",
                did_you_mean(job, project.graph.nodes.keys().map(String::as_str))
            ));
        }
    };
    if let Some(store) = &b.store {
        return Err(err!(
            "{job} is placed in store {store}: adopting its output there is not supported yet"
        ));
    }
    if !path.exists() {
        return Err(err!("{}: no such directory", path.display()));
    }
    let store = cx.open()?;
    // Named by the ids of the project whose lock it is.
    let (lock_path, theirs) = home(&project.lock(), job);
    let mut lock = LockFile::load(&lock_path).pass()?;
    let pin = match b.expect {
        Some(oh) => Pin::Graph(oh),
        None => Pin::Lock {
            recipe: recipe_of(&store, &lock, job, &theirs)?,
            lock: &mut lock,
        },
    };
    let graph_pinned = matches!(pin, Pin::Graph(_));
    let a = adopt_netbuild(&store, &theirs, path, pin).pass()?;
    let oh = a.oh.to_string();
    if a.previous == Some(a.oh) && a.claimed_before {
        println!("{job}: already pinned to {oh}: nothing to do");
        return Ok(ExitCode::SUCCESS);
    }
    if !graph_pinned {
        lock.save().pass()?;
    }
    let came = match &a.how {
        Ingested::Glued { from } => format!("found in store {from}"),
        Ingested::Cached | Ingested::Copied => "copied into the store".to_owned(),
    };
    let was = match a.previous {
        Some(p) if p == a.oh => " (already its pin)".to_owned(),
        Some(p) => format!(" (was {p})"),
        None => String::new(),
    };
    if graph_pinned {
        println!("{job}: adopted {oh}{was}, {came}");
        println!(
            "the program pins this netbuild: set oh=\"{oh}\" there (the lock is left as it is)"
        );
    } else {
        println!(
            "{job}: pinned {oh}{was} in {}, {came}",
            lock_path.file_name().map_or_else(
                || lock_path.display().to_string(),
                |n| n.to_string_lossy().into_owned()
            )
        );
        println!("to pin it in the program instead: oh=\"{oh}\"");
    }
    println!(
        "the next build uses it without running {q}: build now, as until a build uses it \
         `xin store gc` may remove it again"
    );
    if let Some(p) = a.previous.filter(|p| *p != a.oh) {
        println!(
            "once that build is done, `xin store forget oh_{}` removes the old output",
            short(&p)
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// The recipe hash of netbuild `job`: its lock key (D-83). The recipe its latest build ran
/// without a pin, else the pin that build used, else the one pin of a netbuild that names it.
fn recipe_of(store: &Store, lock: &LockFile, job: &str, theirs: &str) -> Res<Ih> {
    let recipe_in = |e: &LockEntry| match &e.spec {
        Value::Object(m) if m.get("kind") == Some(&Value::str("netbuild")) => match m.get("recipe")
        {
            Some(Value::Str(r)) => parse_id::<Ih>(r),
            _ => None,
        },
        _ => None,
    };
    let latest = crate::snapshot::latest_job(store, job)?;
    // Its latest build had no pin for the recipe: the entry names the recipe hash (D-83).
    // Before the pins: those of other recipes stay in the lock and name the job too, and
    // `xin watch` records the pins a job used in all its versions.
    if let Some((_, entry)) = &latest
        && let Some(Value::Str(ih)) = entry.get("ih")
        && let Some(ih) = parse_id::<Ih>(ih)
        && let Some(Value::Object(r)) = store.recipe(&ih).pass()?
        && r.get("kind") == Some(&Value::str("netbuild"))
        && r.contains_key("builder")
    {
        return Ok(ih);
    }
    if let Some((_, entry)) = &latest
        && let Some(Value::Array(keys)) = entry.get("lock")
    {
        let used: BTreeSet<Lock> = keys
            .iter()
            .filter_map(|k| match k {
                Value::Str(k) => parse_id(k),
                _ => None,
            })
            .collect();
        let found: Vec<Ih> = lock
            .entries()
            .filter(|(k, _)| used.contains(k))
            .filter_map(|(_, e)| recipe_in(e))
            .collect();
        if let [r] = found[..] {
            return Ok(r);
        }
    }
    let named: Vec<Ih> = lock
        .entries()
        .filter(|(_, e)| e.used_by.contains(theirs))
        .filter_map(|(_, e)| recipe_in(e))
        .collect();
    match named[..] {
        [r] => return Ok(r),
        [] => {}
        _ => {
            return Err(err!(
                "{job}: {} netbuild pins name it, and its latest build says which one it used \
                 for none of them; build it (`xin build {}`), then adopt",
                named.len(),
                shell_word(job)
            ));
        }
    }
    Err(err!(
        "{job}: no pin of it in the lock and no build of it in the history: build it first \
         (`xin build {}`; it may fail), then adopt",
        shell_word(job)
    ))
}

/// One pin, as `xin lock list` and `show` print it: who uses it, then its spec and pin.
fn print_entry(e: &LockEntry) {
    let used: Vec<&str> = e.used_by.iter().map(String::as_str).collect();
    println!(
        "# used by {}, pinned {} UTC",
        if used.is_empty() {
            "-".to_owned()
        } else {
            used.join(", ")
        },
        crate::format::utc(e.first_pinned * 1000)
    );
    let entry = Value::object([("spec", e.spec.clone()), ("pin", e.pin.clone())]);
    print!("{}", String::from_utf8_lossy(&entry.pretty()));
}

/// "no pin is used by `job`", with the job ids that use pins and look like it.
fn not_found(l: &LockFile, job: &str) -> String {
    let users: BTreeSet<&str> = l
        .entries()
        .flat_map(|(_, e)| e.used_by.iter().map(String::as_str))
        .collect();
    format!("no pin is used by {job}{}", did_you_mean(job, users))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::time::Duration;
    use xin_graph::Status;
    use xin_graph::snapshot::{SnapshotInput, record};

    /// The recipe changed, and its run failed without a pin: that recipe is the one adopted
    /// for, not the earlier one, whose pin is still in the lock. Also when the snapshot says
    /// the job used that pin, as `xin watch` does of its earlier versions.
    #[test]
    fn a_failed_recipe_comes_before_an_earlier_ones_pin() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::init(&tmp.path().join("s"), Default::default()).unwrap();
        let recipe = |script: &str| {
            let r = Value::object([
                ("kind", Value::str("netbuild")),
                ("builder", Value::str(script)),
            ]);
            store.put_recipe(&r).unwrap()
        };
        let (old, new) = (recipe("old"), recipe("new"));
        let oh = Value::str("data").encode_with_id::<xin_store::Oh>().1;
        let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
        let key = xin_graph::eval::netbuild_key(&old);
        lock.pin(&key, xin_graph::eval::netbuild_pin_value(&oh), Some("net"));
        assert_eq!(recipe_of(&store, &lock, "net", "net").unwrap(), old);

        for used in [vec![], vec![LockFile::key(&key)]] {
            let failed = Status::Failed {
                why: "exit code 1".into(),
                ih: Some(new),
                record: None,
                kept: None,
                wall: Duration::ZERO,
            };
            let eval = xin_graph::Evaluation {
                nodes: vec![("net".into(), failed)],
                lock_used: BTreeMap::from([("net".into(), used.into_iter().collect())]),
                ..Default::default()
            };
            let input = SnapshotInput {
                graph: b"{}",
                lock_before: None,
                targets: &[],
                root: tmp.path(),
                sources: &[],
                leaves: None,
                ephemeral: &[],
            };
            record(&store, &input, None, &eval).unwrap();
            assert_eq!(recipe_of(&store, &lock, "net", "net").unwrap(), new);
        }
    }
}
