//! `xin lock list|update` (D-23): the lock file's pins (TOFU).

use std::process::ExitCode;

use clap::Subcommand;
use clap_complete::engine::ArgValueCompleter;
use std::path::PathBuf;
use xin_store::{LockFile, Pass, Value};

use crate::{Res, complete, log};

#[derive(Subcommand)]
pub(crate) enum LockCmd {
    /// List the pins.
    List {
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
    match cmd {
        LockCmd::List { lock } => {
            let l = LockFile::load(&lock).pass()?;
            for (_, e) in l.entries() {
                let used: Vec<&str> = e.used_by.iter().map(String::as_str).collect();
                println!(
                    "# used by {}, pinned {} UTC",
                    if used.is_empty() {
                        "-".to_owned()
                    } else {
                        used.join(", ")
                    },
                    log::utc(e.first_pinned * 1000)
                );
                let entry = Value::object([("spec", e.spec.clone()), ("pin", e.pin.clone())]);
                print!("{}", String::from_utf8_lossy(&entry.pretty()));
            }
        }
        LockCmd::Update { jobs, all, lock } => {
            let mut l = LockFile::load(&lock).pass()?;
            let mut n = if all { l.unpin_all() } else { 0 };
            for j in &jobs {
                let k = l.unpin_job(j);
                if k == 0 {
                    eprintln!("xin: no pin is used by {j}");
                }
                n += k;
            }
            l.save().pass()?;
            println!("removed {n} pin(s); the next build pins again");
        }
    }
    Ok(ExitCode::SUCCESS)
}
