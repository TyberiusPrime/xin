//! `xin lock list|show|update` (D-23): the lock file's pins (TOFU).

use std::collections::BTreeSet;
use std::process::ExitCode;

use clap::Subcommand;
use clap_complete::engine::ArgValueCompleter;
use std::path::PathBuf;
use xin_store::{LockEntry, LockFile, Pass, Value};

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
}

/// `xin lock …`.
pub(crate) fn run(cmd: LockCmd) -> Res<ExitCode> {
    let (LockCmd::List { lock } | LockCmd::Show { lock, .. } | LockCmd::Update { lock, .. }) = &cmd;
    if !lock.exists() {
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
            let l = LockFile::load(&lock).pass()?;
            let mut found = false;
            for (_, e) in l.entries().filter(|(_, e)| e.used_by.contains(&job)) {
                print_entry(e);
                found = true;
            }
            if !found {
                return Err(err!("{}", not_found(&l, &job)));
            }
        }
        LockCmd::Update { jobs, all, lock } => {
            let mut l = LockFile::load(&lock).pass()?;
            let mut n = if all { l.unpin_all() } else { 0 };
            let mut missing = 0;
            for j in &jobs {
                let k = l.unpin_job(j);
                if k == 0 {
                    eprintln!("xin: {}", not_found(&l, j));
                    missing += 1;
                }
                n += k;
            }
            if n > 0 {
                l.save().pass()?;
                println!("removed {n} pin(s); the next build pins again");
            }
            if n == 0 && missing == 0 {
                println!("no pins to remove");
            }
            if missing > 0 {
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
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
    let near = similar(job, users);
    if near.is_empty() {
        format!("no pin is used by {job}")
    } else {
        format!(
            "no pin is used by {job}\n  did you mean: {}?",
            near.join(", ")
        )
    }
}

/// The candidates that contain `what` (or are contained in it), or are a few edits away from
/// it, closest first; at most five.
fn similar<'a>(what: &str, candidates: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let w = what.to_lowercase();
    let mut near: Vec<(usize, &str)> = candidates
        .into_iter()
        .filter_map(|c| {
            let l = c.to_lowercase();
            let d = distance(&w, &l);
            let close = d <= (w.chars().count() / 3).max(2);
            (close || (!w.is_empty() && (l.contains(&w) || w.contains(&l)))).then_some((d, c))
        })
        .collect();
    near.sort();
    near.into_iter().take(5).map(|(_, c)| c).collect()
}

/// The Levenshtein distance between `a` and `b`, in chars.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let next = (prev + usize::from(ca != cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            prev = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances() {
        assert_eq!(distance("", "abc"), 3);
        assert_eq!(distance("kitten", "sitting"), 3);
        assert_eq!(distance("same", "same"), 0);
    }

    #[test]
    fn similar_by_substring_and_edits() {
        let ids = ["fetch/genome", "fetch/annotation", "nix/samtools", "align"];
        assert_eq!(similar("genome", ids), ["fetch/genome"]);
        assert_eq!(similar("fetch", ids), ["fetch/genome", "fetch/annotation"]);
        assert_eq!(similar("nix/samtool", ids), ["nix/samtools"]);
        assert_eq!(similar("alnig", ids), ["align"]);
        assert!(similar("zzzzzz", ids).is_empty());
    }
}
