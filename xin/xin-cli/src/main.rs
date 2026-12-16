//! `xin` command line. For now: store management and inspecting failed builds.

mod accessed;
mod check;
mod complete;
mod error;
mod forget;
mod interrupt;
mod job;
mod keys;
mod log;
mod prune;
mod snapshot;
mod statusbar;
mod style;
mod watch;

use crate::error::{Context, Wrap};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{BufRead, IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;

use clap::{CommandFactory, Parser, Subcommand};
use clap_complete::engine::ArgValueCompleter;
use fs_err as fs;
use xin_sandbox::cgroup::CgroupError;
use xin_sandbox::{NixSpec, Supervisor};
use xin_store::{Id, InitOptions, LockFile, Pass, Report, Store, Value, passed};

/// How many lines of a failed run's stderr its FAILED line shows.
const STDERR_TAIL: usize = 10;

#[derive(Parser)]
#[command(
    name = "xin",
    version,
    about = "A scientific build & workflow system",
    after_help = "Tab completion of commands, job ids, exports and snapshots, in your shell's startup file:\n  bash: source <(COMPLETE=bash xin)\n  zsh:  source <(COMPLETE=zsh xin)\n  fish: COMPLETE=fish xin | source"
)]
struct Cli {
    /// The store to operate on [default: `.xin/store` in the project root (for
    /// `build`) or in the current directory].
    #[arg(long, global = true)]
    store: Option<PathBuf>,
    /// Colour in the output: `auto` on a terminal, unless `NO_COLOR` is set.
    #[arg(long, global = true, value_enum, default_value_t = style::When::Auto)]
    color: style::When,
    /// No status line at the bottom of the terminal (`build`, `watch`).
    #[arg(long, global = true)]
    no_status: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    // D-74
    /// Set up a project: an example `xinfile.py`, editor settings, `.gitignore`.
    ///
    /// Writes an example graph program (`xinfile.py`) if there is none, adds what editors and
    /// checkers need to `pyproject.toml` (the `xin` stubs in `.xin/py`, Python 3.14, ruff's
    /// rules for the program), and ignores the generated files in `.gitignore`. Safe to run
    /// again, e.g. in a fresh clone: it never overwrites the program.
    Init {
        /// The project directory (created if missing).
        #[arg(default_value = ".")]
        dir: PathBuf,
    },
    // D-74
    /// Run the graph program and write its graph (`xin.json`), without building it.
    ///
    /// What the program reads with `await xin.read…` is built (IFD rounds), nothing else.
    Eval {
        /// The graph program [default: `xinfile.py`].
        #[arg(short, long, default_value = xin_py::PROGRAM)]
        file: PathBuf,
    },
    /// Internal: the graph program's sandboxed child (D-74).
    #[command(name = "py-child", hide = true)]
    PyChild {
        project: PathBuf,
        program: PathBuf,
        #[arg(long)]
        stubs: bool,
    },
    // D-36, D-60, D-61
    /// Build a graph, and link the target export's results.
    ///
    /// Ingest and resolve its leaves, build what isn't in the store yet, and assemble the target
    /// export's view: live in `<view>-live/`, then `<view>/` if every entry is there, else
    /// `<view>-partial/`.
    Build {
        /// The graph program (`.py`) or graph file (`.json`); its directory is the project
        /// root [default: `xinfile.py` if there is one, else `xin.json`]. A program's graph is
        /// written to `xin.json` next to it.
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Exports, job ids or globs (quoted: `'align/*'`, `'qc/**'`, as in `xin.tree`) to
        /// build, with what they need. Default: the `default` export (without one, every node
        /// nothing uses), in `xin-results/`. One export: `xin-results-<name>/`; else their
        /// union, in `xin-results-adhoc/`.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        targets: Vec<String>,
        /// Use at most this many CPUs for builds (default: all this process may use).
        #[arg(short = 'j', long)]
        cores: Option<usize>,
        /// Reserve at most this much memory for builds, e.g. `16G` (default: 90% of what
        /// is available now).
        #[arg(long, value_parser = parse_memory)]
        memory: Option<u64>,
        /// Show only the jobs that did something or went wrong: no cache hits, no leaves
        /// that were already there, and no summary unless something failed.
        #[arg(short, long)]
        quiet: bool,
    },
    // D-53
    /// Build, then rebuild whenever the graph or a source changes.
    ///
    /// When the graph program (or a file it loaded), the graph file or an ingest node's source
    /// changes, take the new version at once. Jobs
    /// whose recipe and inputs are unchanged keep running; running jobs that are no longer wanted
    /// are cancelled. Every version is a snapshot.
    Watch {
        /// The graph program or graph file, as for `build`.
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Exports or job ids to build (with what they need), as for `build`.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        targets: Vec<String>,
        /// Use at most this many CPUs for builds (default: all this process may use).
        #[arg(short = 'j', long)]
        cores: Option<usize>,
        /// Reserve at most this much memory for builds, e.g. `16G` (default: 90% of what
        /// is available now).
        #[arg(long, value_parser = parse_memory)]
        memory: Option<u64>,
    },
    /// One job: what it is, its logs, a shell in its sandbox, what it used, its history.
    #[command(subcommand)]
    Job(JobCmd),
    // D-93
    /// Run jobs again and compare their outputs with their result (reproducibility).
    ///
    /// The jobs reproduced least go first, and one of each group before the rest of it. Each
    /// job is run until its result was reproduced `--times` times; an interrupted check goes on
    /// next time. Different outputs are a conflict: the jobs that use it wait until the job is
    /// made deterministic. `xin check report`: how far a tree is checked; `xin check diff
    /// <job>`: which files differ.
    Check(Box<CheckArgs>),
    // D-72
    /// Snapshots (every build is one): list, show, diff, link, clone, bookmark.
    #[command(subcommand, visible_alias = "snap")]
    Snapshot(SnapshotCmd),
    // D-23
    /// Inspect and update the lock file (TOFU pins).
    #[command(subcommand)]
    Lock(LockCmd),
    /// Stores: create, remove, collect garbage, clone, attach, upgrade.
    #[command(subcommand)]
    Store(StoreCmd),
    // D-34
    /// Inspect kept failed builds.
    #[command(subcommand)]
    Failed(FailedCmd),
    // D-35
    /// Nix nodes.
    #[command(subcommand)]
    Nix(NixCmd),
    // D-48
    /// Serve a store to other machines: signed lookups.
    ///
    /// Plain HTTP; put TLS and access control in front of it.
    Serve {
        /// The store to serve.
        store: PathBuf,
        /// `host:port` to listen on.
        #[arg(long, default_value = "127.0.0.1:8173")]
        listen: String,
        /// The secret key to sign claims with (`xin key generate`).
        #[arg(long)]
        key: PathBuf,
        /// Worker threads.
        #[arg(long, default_value_t = 8)]
        threads: usize,
    },
    // D-48
    /// Signing keys.
    #[command(subcommand)]
    Key(KeyCmd),
    // D-52
    /// Copy jobs' latest results into a remote's store over ssh.
    ///
    /// Copies their runtime closure, the Nix paths it references (as copies), recipes and claims.
    /// The remote needs `ssh` in the graph and `xin` on its PATH; `XIN_SSH` replaces the ssh
    /// command.
    Push {
        /// One of the graph's `remotes`.
        #[arg(add = ArgValueCompleter::new(complete::remotes))]
        remote: String,
        /// Job ids or globs, quoted (`'align/*'`; default: every job with a result).
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        jobs: Vec<String>,
    },
}

#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true)]
struct CheckArgs {
    #[command(subcommand)]
    cmd: Option<CheckCmd>,
    /// Exports, job ids or globs (quoted: `'align/*'`), with the jobs they need, as for `build`
    /// (default: every job of the build checked).
    #[arg(add = ArgValueCompleter::new(complete::jobs))]
    targets: Vec<String>,
    /// Check this build: `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix [default: the
    /// latest].
    #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
    snap: Option<String>,
    /// How many times each result must have been reproduced.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..))]
    times: u64,
    /// Run with another CPU count than the run compared with (half, or 2 instead of 1): a
    /// result that depends on it differs.
    #[arg(long)]
    vary_cores: bool,
    /// Run jobs with a prelude without their fork host.
    #[arg(long)]
    cold: bool,
    /// Check at most this many jobs of each group (the least checked, the cheapest).
    #[arg(long, value_name = "K")]
    per_group: Option<usize>,
    /// Start no job after this long, e.g. `90m`, `2h` (or `500ms`); what isn't started stays
    /// unchecked.
    #[arg(long, value_parser = parse_duration)]
    budget: Option<std::time::Duration>,
    /// Leave out the jobs this glob or job id matches (repeatable). It is written into the
    /// check's record.
    #[arg(add = ArgValueCompleter::new(complete::jobs), long, value_name = "GLOB")]
    skip: Vec<String>,
    #[command(flatten)]
    kinds: KindArgs,
    /// Use at most this many CPUs for builds (default: all this process may use).
    #[arg(short = 'j', long)]
    cores: Option<usize>,
    /// Reserve at most this much memory for builds, e.g. `16G`.
    #[arg(long, value_parser = parse_memory)]
    memory: Option<u64>,
}

/// Which kinds of job a check (or its report) is about.
#[derive(clap::Args, Clone)]
struct KindArgs {
    /// Check these kinds of job too: `netbuilds`, `fetches` (their result is what the network
    /// gave), `builds`, `placed` (jobs whose outputs are in another store). Repeatable or
    /// comma-separated. Default: builds and placed.
    #[arg(long, value_enum, value_delimiter = ',', value_name = "KIND")]
    include: Vec<check::Kind>,
    /// Leave these kinds of job out (as for --include).
    #[arg(long, value_enum, value_delimiter = ',', value_name = "KIND")]
    exclude: Vec<check::Kind>,
}

impl KindArgs {
    fn kinds(&self) -> check::Kinds {
        check::Kinds::new(&self.include, &self.exclude)
    }
}

#[derive(Subcommand)]
enum CheckCmd {
    /// How far the jobs are checked: per group, reproduced, unchecked, differing.
    Report {
        /// Exports, job ids or globs, as for `xin check` (default: every job of the build).
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        targets: Vec<String>,
        /// `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix [default: the latest].
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
        /// As JSON.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        kinds: KindArgs,
    },
    /// Which files differ between a job's result and the other outputs its runs gave.
    Diff {
        /// A job id.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        /// Look it up in this snapshot instead of the latest one that has it.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
    },
}

#[derive(Subcommand)]
enum SnapshotCmd {
    // D-37
    /// The dated history of builds (snapshots), newest last.
    ///
    /// A job's history: `xin job history <job>`.
    List {
        /// How many snapshots to look at.
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
    },
    /// Show a snapshot: its jobs, their states and outputs, and the files it keeps.
    ///
    /// The files are the graph and the sources it was made from: print them with `--graph`
    /// and `--source`.
    Show {
        /// `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), default_value = "HEAD")]
        snapshot: String,
        /// Print this source file as it was (e.g. `main.py`).
        #[arg(long, value_name = "PATH", conflicts_with = "graph")]
        source: Option<String>,
        /// Print the graph.
        #[arg(long)]
        graph: bool,
    },
    // D-68
    /// Make a new working directory from a snapshot, to rebuild or branch off from it.
    ///
    /// It gets the snapshot's sources, `xin.json` and `xin.lock`, its ingested data and its results
    /// (links), over the same project store, so everything it built is there. It has its own
    /// history, starting at the snapshot; bookmarks are shared. `dir` must not exist; it may be
    /// inside the project. Delete it with `rm -rf`.
    Clone {
        /// `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix.
        #[arg(add = ArgValueCompleter::new(complete::snapshots))]
        snapshot: String,
        dir: PathBuf,
    },
    // D-55, D-60
    /// Link a snapshot's results into a directory, laid out like that build's view.
    ///
    /// Default directory: `xin-results@<bookmark>` or `xin-results@<hash>` in the project root;
    /// those keep their outputs alive in `xin store gc`. Entries no longer in the store are listed. Run
    /// again to update it: stale links are replaced, while files and directories you added there
    /// are left alone.
    Link {
        /// `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix.
        #[arg(add = ArgValueCompleter::new(complete::snapshots))]
        snapshot: String,
        dir: Option<PathBuf>,
        /// Every job's outputs at `<job id>/<output>` instead.
        #[arg(long)]
        jobs: bool,
    },
    /// Compare two snapshots by job id.
    ///
    /// The header says when each was built and what names it has (HEAD, `HEAD~n`, bookmarks).
    Diff {
        #[arg(add = ArgValueCompleter::new(complete::snapshots))]
        from: String,
        #[arg(add = ArgValueCompleter::new(complete::snapshots), default_value = "HEAD")]
        to: String,
    },
    // D-55
    /// Name a snapshot (default: HEAD); without arguments, list bookmarks.
    ///
    /// An existing name is only moved with `--force`. In a project, the bookmark's outputs are
    /// linked in `xin-results@<name>/`; deleting the bookmark removes that view.
    Bookmark {
        name: Option<String>,
        #[arg(add = ArgValueCompleter::new(complete::snapshots))]
        snapshot: Option<String>,
        /// Delete the bookmark instead.
        #[arg(short, long)]
        delete: bool,
        /// Move an existing bookmark to this snapshot (otherwise that is an error).
        #[arg(short, long, conflicts_with = "delete")]
        force: bool,
    },
}

#[derive(Subcommand)]
enum JobCmd {
    /// What a job is and what happened to it, and its script.
    ///
    /// State, outputs, base, inputs (by job), env, its latest run, and its script.
    Show {
        /// A job id.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        /// Look it up in this snapshot instead of the latest one that has it.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
        /// Print only the script (or command), e.g. to pipe it somewhere.
        #[arg(long)]
        script: bool,
    },
    /// The runs behind an object or job, and their logs.
    ///
    /// The run list and headers go to stderr, the log itself to stdout.
    Log {
        /// `<job id>[:<output>]`, a path into the store (in `xin-results/` or any other result
        /// view, e.g. `xin-results-<export>/…`), or a hash prefix of an object or job (`oh_…`,
        /// `ih_…`, or bare hex).
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        what: String,
        /// Show only stdout, without a header (default: stdout, then stderr, each under a
        /// header).
        #[arg(long, conflicts_with = "stderr")]
        stdout: bool,
        /// Show only stderr, without a header.
        #[arg(long)]
        stderr: bool,
        /// Only list the runs (omit stdout / stderr).
        #[arg(long, short)]
        list: bool,
        /// Look the job id up in this snapshot instead of the latest one that has it:
        /// `HEAD~n`, a bookmark or a snapshot hash prefix (see `xin job history <job>`).
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
        /// Show the log of every run, not just the latest.
        #[arg(long, short)]
        all: bool,
        /// Show the log of run N (the N of `run N/M` in the list) instead of the latest's,
        /// with everything it used.
        #[arg(long, short, value_name = "N", conflicts_with_all = ["all", "list"])]
        run: Option<usize>,
        /// The runs of every version the job id had (each ih over the snapshots), not only
        /// of its current one: its literal last run, whatever its inputs were then.
        #[arg(long, conflicts_with = "snap")]
        history: bool,
    },
    // D-57
    /// What the latest traced run of a job used, per input.
    ///
    /// Paths opened or executed, and paths only looked up (stat, or missing). Unused inputs may be
    /// unneeded. Tracing is enabled with `"trace": true` in a job's `meta`.
    Accessed {
        /// `<job id>`, `<job id>:<output>`, or a hash prefix of an object or job.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        what: String,
        /// List the paths, too.
        #[arg(long, short)]
        paths: bool,
    },
    /// A shell in a job's sandbox, its command in /etc/xin/rerun.
    ///
    /// A failed job: its kept attempt, outputs writable. A built one: writable copies of its
    /// outputs, removed on exit; nothing done there changes its result.
    Enter {
        /// A job id, or what `xin failed list` prints (`failed/<ih-prefix>/<attempt>`), the path a build prints for it, or an ih prefix.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        /// Look the job up in this snapshot instead of the latest one that has it.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
    },
    /// A job's states and outputs over the snapshots.
    ///
    /// With a glob (quoted: `'align/*'`), every matching job's.
    History {
        /// A job id, a glob, or a path into the store (in `xin-results/` or any other result
        /// view): the job that has it as an output.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        job: String,
        /// How many snapshots to look at.
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum KeyCmd {
    /// Make a new secret key and print its public key (what projects list as trusted).
    Generate {
        /// The key's name, e.g. `lab-server-1`.
        name: String,
        /// Where to write the secret key (never overwritten; readable by you only).
        #[arg(long)]
        out: PathBuf,
    },
    /// Print the public key of a secret key file.
    Public { key: PathBuf },
}

#[derive(Subcommand)]
enum NixCmd {
    /// Resolve a flake attribute or an expression to Nix store paths.
    ///
    /// Answers from the lock file if possible, otherwise evaluates, builds and pins. Imports the
    /// result into the store (rooted).
    Resolve {
        /// Flake reference, e.g. `github:NixOS/nixpkgs/<rev>` or `path:./tools/x`.
        flake: String,
        /// Attribute of the flake (default: its default package).
        #[arg(long, conflicts_with = "expr")]
        attr: Option<String>,
        /// A function applied to the flake's package set, e.g.
        /// `pkgs: pkgs.python3.withPackages (ps: [ ps.pandas ])`.
        #[arg(long)]
        expr: Option<String>,
        /// The lock file.
        #[arg(long, default_value = "xin.lock")]
        lock: PathBuf,
    },
}

#[derive(Subcommand)]
enum LockCmd {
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

#[derive(Subcommand)]
enum StoreCmd {
    // D-52
    /// Receive a push on stdin, answering on stdout (`xin push` runs this over ssh).
    Receive,
    /// Create a store (at PATH, or at --store).
    Init {
        path: Option<PathBuf>,
        /// A store for several users (one group): its directories are group-writable and
        /// setgid, and its GC honours other processes instead of needing the store alone.
        #[arg(long)]
        shared: bool,
        /// Objects readable by everyone, not just the group.
        #[arg(long)]
        world: bool,
    },
    /// List the project's stores: its own and those its graph (`xin.json`) declares.
    List,
    /// List the project roots registered in a store (at --store).
    Roots {
        /// Mark roots not refreshed for this many days as stale.
        #[arg(long, default_value_t = 90)]
        stale_days: i64,
    },
    /// Remove a project's root from a store (at --store).
    ///
    /// What only it kept alive becomes collectable. For projects that are gone; a live project
    /// re-registers on its next build.
    Unroot {
        /// The project id (as `xin store roots` shows it), or a unique prefix.
        project: String,
    },
    /// Remove jobs' outputs from the store, so that the next build runs them again.
    ///
    /// Takes exports (their jobs, not what they need) and globs over job ids as `xin build`
    /// does (`'align/*'`, `'qc/**'`): build jobs only, from the latest build (or --snap). And
    /// what `xin job log` takes: a job id (all its outputs), `job:output`, a path in the
    /// result view, a hash prefix. An object that another object staying in the store refers
    /// to is kept (that one would break); ones given together go together.
    Forget {
        #[arg(add = ArgValueCompleter::new(complete::jobs), required = true)]
        what: Vec<String>,
        /// Only say what would be removed.
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// Resolve exports and globs in this snapshot instead of the latest build.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
    },
    // D-41, D-104
    /// Collect garbage: objects no kept snapshot needs, unused Nix roots, failed attempts.
    ///
    /// Snapshots kept: HEAD, bookmarks, today, the last earlier day with changes, and the earliest
    /// and median build of each earlier day with changes (see --days).
    Gc {
        /// Only show what would be deleted.
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// Also delete unused objects that were copied in by `ingest`. Their source may
        /// have changed since, so they can be irreplaceable.
        #[arg(long)]
        remove_ingested: bool,
        /// How many earlier days with changes keep their earliest and median build (default:
        /// the program's `xin.retention`, else 30).
        #[arg(long)]
        days: Option<usize>,
        /// List every kept snapshot.
        #[arg(short, long)]
        verbose: bool,
        /// Report project roots (of a shared store) not refreshed for this many days.
        #[arg(long, default_value_t = 90)]
        stale_days: i64,
        /// Don't collect: only delete the trash of earlier collections, whoever owns it.
        /// Other users' trash needs root (e.g. a cron job for a shared store).
        #[arg(long, conflicts_with_all = ["dry_run", "remove_ingested"])]
        sweep: bool,
    },
    // D-105
    /// Forget old snapshots, and the records and logs only they needed.
    ///
    /// By default the snapshots `xin store gc` no longer keeps the outputs of (see --days), or
    /// with --before those made before a date. HEAD, bookmarks and snapshots a result view is
    /// named after (`xin-results@<snapshot>/`) stay. With them go the recipes, execution records
    /// and logs of jobs no remaining snapshot has and whose result is gone from the store, and
    /// the failed runs of every job that succeeded later, and the pins in the project's
    /// `xin.lock` that only pruned snapshots used. The history says where snapshots were
    /// pruned. `xin store gc` afterwards collects the objects only they needed.
    Prune {
        /// Only show what would be pruned.
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// Don't ask for confirmation.
        #[arg(short, long)]
        yes: bool,
        /// How many earlier days with changes keep their earliest and median build (as in
        /// `xin store gc`; default: the program's `xin.retention`, else 30).
        #[arg(long, conflicts_with = "before")]
        days: Option<usize>,
        /// Instead: prune every snapshot made before this local date or time
        /// (`2026-11-30`, `2026-11-30 14:00`).
        #[arg(long, value_name = "DATE")]
        before: Option<String>,
        /// List every kept snapshot.
        #[arg(short, long)]
        verbose: bool,
        /// Leave `xin.lock` as it is (else the pins only pruned snapshots used go too).
        #[arg(long)]
        keep_pins: bool,
    },
    // D-100
    /// Make a new store with only what building some targets needs, as of one snapshot.
    ///
    /// The snapshot is the latest build, or any other with --snap. For each job those targets
    /// need: its recipe, realisation, the attempt that made it (record and logs), its outputs and
    /// what its recipe reads, with their closure (Nix imports too). Plus the snapshot itself
    /// (graph, lock, source files) as HEAD. Nothing else: no other snapshots, bookmarks, failed
    /// attempts or caches. Every object is hashed again as it is copied. Every job needed must
    /// have a result in that snapshot.
    PrunedClone {
        /// Where the new store goes: a new or empty directory.
        dir: PathBuf,
        /// Exports, job ids or globs, as `xin build` takes them. Default: what a plain
        /// `xin build` builds.
        #[arg(add = ArgValueCompleter::new(complete::jobs))]
        targets: Vec<String>,
        /// Clone from this snapshot instead of the latest build.
        #[arg(add = ArgValueCompleter::new(complete::snapshots), long, visible_alias = "snapshot")]
        snap: Option<String>,
        /// Copy the data of references into the new store, as ingested inputs: the store holds
        /// everything then. Their data must still be what the build read.
        #[arg(long)]
        ingest_references: bool,
    },
    /// Where jobs' results are, compared with where the graph wants them (`meta.store`).
    #[command(subcommand)]
    Locations(LocationsCmd),
    /// The Nix paths of the project's `nix` nodes.
    #[command(subcommand)]
    Nix(StoreNixCmd),
    // D-73
    /// Repair the project after it or one of its stores moved.
    ///
    /// Re-registers Nix GC roots, points glue stubs at the graph's `stores`, and refreshes the
    /// project's roots there. (A moved store: fix its path in the graph first.)
    Attach,
    /// Convert a store of an older format to this one (at PATH, or at --store).
    ///
    /// Moves each manifest's file tree into a file of its own. Run it while nothing else uses
    /// the store; an interrupted upgrade goes on when run again.
    Upgrade { path: Option<PathBuf> },
    /// Remove a store and everything in it (at PATH, or at --store).
    Rm {
        path: Option<PathBuf>,
        /// Don't ask for confirmation.
        #[arg(short, long)]
        yes: bool,
        /// Remove even if other processes hold a lease on the store.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum StoreNixCmd {
    /// Copy the `nix` nodes' paths into the store, with what they were made from.
    ///
    /// For each path pinned in `xin.lock`: the path and its runtime closure, its derivation
    /// and every derivation it was built from, the plain sources, the downloads (the outputs
    /// of fixed-output derivations) and the flake's sources, nixpkgs included. The store then
    /// no longer needs the host's Nix store for them, and has what it takes to rebuild them
    /// without network. Paths already archived are skipped.
    Archive {
        /// Only the `nix` nodes these jobs use (job ids, as in `xin.lock`).
        jobs: Vec<String>,
        /// Only list what would be archived.
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum LocationsCmd {
    /// List the jobs whose result is not in the store the graph wants it in.
    ///
    /// That is the store their `meta.store` names, or the project store; shows where it is
    /// instead. Exit status 1 if there are any.
    Verify {
        /// List every job, not only the misplaced ones.
        #[arg(short, long)]
        all: bool,
    },
    /// Copy every misplaced job's result into the store the graph wants it in.
    ///
    /// Up into a shared store, down into the project store, or across, and claims it there.
    /// Logged like a build: execution records and a snapshot.
    #[command(name = "makeitso")]
    MakeItSo {
        /// Also drop the other copies: the project's own copy of a result placed elsewhere
        /// (needs the project store to ourselves), and in other stores whatever no other
        /// project and no running process needs.
        #[arg(long)]
        remove: bool,
    },
}

#[derive(Subcommand)]
enum FailedCmd {
    /// List kept failed attempts with their reason.
    List,
    /// Delete kept failures.
    Gc {
        /// Keep the newest N attempts per job.
        #[arg(long, default_value_t = 0)]
        keep: usize,
    },
}

pub(crate) use error::Res;

fn main() -> ExitCode {
    // Shell completion (D-96): with COMPLETE=<shell> set, answer the shell and exit.
    clap_complete::CompleteEnv::with_factory(Cli::command).complete();
    // `xin snapshot list | head`: die quietly on a closed pipe like other command line tools,
    // instead of Rust's default of ignoring SIGPIPE and panicking in println!.
    // SAFETY: called before any threads are started; SIG_DFL is always a valid handler.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let cli = Cli::parse();
    style::init(cli.color);
    match run(cli) {
        Ok(code) => code,
        // The graph program's error is shown already, ending with its exception (Python's
        // order): nothing after it.
        Err(e)
            if matches!(
                e.downcast_ref::<xin_py::PyError>(),
                Some(xin_py::PyError::Reported(_))
            ) =>
        {
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("{} {e}", style::xin_error());
            error::print_trace(&e);
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Res<ExitCode> {
    if let Cmd::Build {
        file,
        targets,
        cores,
        memory,
        quiet,
    } = &cli.cmd
    {
        let budget = xin_graph::Budget::detect().limited(*cores, *memory);
        return build(
            cli.store.clone(),
            file.as_deref(),
            targets,
            budget,
            false,
            *quiet,
            !cli.no_status,
        );
    }
    if let Cmd::Watch {
        file,
        targets,
        cores,
        memory,
    } = &cli.cmd
    {
        let budget = xin_graph::Budget::detect().limited(*cores, *memory);
        return build(
            cli.store.clone(),
            file.as_deref(),
            targets,
            budget,
            true,
            false,
            !cli.no_status,
        );
    }
    if let Cmd::PyChild {
        project,
        program,
        stubs,
    } = &cli.cmd
    {
        xin_py::child(project, program, *stubs);
    }
    if let Cmd::Init { dir } = &cli.cmd {
        return init(dir);
    }
    if let Cmd::Eval { file } = &cli.cmd {
        let ev = run_program(file, cli.store.as_deref()).pass()?;
        let graph = xin_graph::parse(&ev.text)
            .wrap(|e| format!("{}: {e}", file.with_file_name("xin.json").display()))?;
        println!(
            "{}: {} node(s)",
            file.with_file_name("xin.json").display(),
            graph.nodes.len()
        );
        return Ok(ExitCode::SUCCESS);
    }
    let store_path = cli.store.unwrap_or_else(|| PathBuf::from(".xin/store"));
    match cli.cmd {
        Cmd::Build { .. }
        | Cmd::Watch { .. }
        | Cmd::PyChild { .. }
        | Cmd::Init { .. }
        | Cmd::Eval { .. } => unreachable!("handled above"),
        Cmd::Snapshot(SnapshotCmd::List { limit }) => {
            let s = Store::open(&store_path, None).pass()?;
            snapshot::history(&s, None, limit)?;
        }
        Cmd::Job(JobCmd::History { job, limit }) => {
            let s = Store::open(&store_path, None).pass()?;
            let job = match log::job_of_path(
                &s,
                std::path::Path::new(xin_graph::results::RESULTS_DIR),
                &job,
            )? {
                Some((id, output)) => {
                    eprintln!("{job}: output {output} of job {id}");
                    id
                }
                None => job,
            };
            snapshot::history(&s, Some(&job), limit)?;
        }
        Cmd::Job(JobCmd::Show { job, snap, script }) => {
            let s = Store::open(&store_path, None).pass()?;
            let snap = snap.map(|r| snapshot::resolve_snap(&s, &r)).transpose()?;
            job::show(&s, &job, snap.as_ref(), script)?;
        }
        Cmd::Check(c) => match *c {
            CheckArgs {
                cmd:
                    Some(CheckCmd::Report {
                        targets,
                        snap,
                        json,
                        kinds,
                    }),
                ..
            } => {
                let s = Store::open(&store_path, None).pass()?;
                let snap = snap.map(|r| snapshot::resolve_snap(&s, &r)).transpose()?;
                return check::report(
                    &s,
                    &store_path,
                    snap.as_ref(),
                    &targets,
                    &kinds.kinds(),
                    json,
                );
            }
            CheckArgs {
                cmd: Some(CheckCmd::Diff { job, snap }),
                ..
            } => {
                let s = Store::open(&store_path, None).pass()?;
                let snap = snap.map(|r| snapshot::resolve_snap(&s, &r)).transpose()?;
                return check::diff(&s, &store_path, &job, snap.as_ref());
            }
            CheckArgs {
                cmd: None,
                targets,
                snap,
                times,
                vary_cores,
                cold,
                per_group,
                budget,
                skip,
                kinds,
                cores,
                memory,
            } => {
                // First: it may re-execute us in a delegated scope, which would lose an open store's lease.
                let sup = supervisor()?;
                let s = Store::open(&store_path, None).pass()?;
                let snap = snap.map(|r| snapshot::resolve_snap(&s, &r)).transpose()?;
                let args = check::RunArgs {
                    targets,
                    snap,
                    cold,
                    vary_cores,
                    times: times as usize,
                    per_group,
                    budget,
                    skip,
                    kinds: kinds.kinds(),
                    cores,
                    memory,
                };
                return check::run(&s, &store_path, &sup, &args);
            }
        },
        Cmd::Job(JobCmd::Enter { job, snap }) => {
            // First: it may re-execute us in a delegated scope, which would lose an open store's lease.
            let sup = supervisor()?;
            let s = Store::open(&store_path, None).pass()?;
            let snap = snap.map(|r| snapshot::resolve_snap(&s, &r)).transpose()?;
            return job::enter(&s, &sup, &job, snap.as_ref());
        }
        Cmd::Snapshot(SnapshotCmd::Show {
            snapshot,
            source,
            graph,
        }) => {
            let s = Store::open(&store_path, None).pass()?;
            let snap = snapshot::resolve_snap(&s, &snapshot)?;
            if graph || source.is_some() {
                snapshot::show_file(&s, &snap, source.as_deref())?;
            } else {
                snapshot::show(&s, &snap)?;
            }
        }
        Cmd::Snapshot(SnapshotCmd::Clone { snapshot, dir }) => {
            let s = Store::open(&store_path, None).pass()?;
            let snap = snapshot::resolve_snap(&s, &snapshot)?;
            if project_of(&store_path).is_none() || s.header().shared {
                return Err(err!(
                    "not a project store (<project>/.xin/store): `xin snapshot clone` clones a project"
                ));
            }
            snapshot::clone(&s, &snap, &dir)?;
        }
        Cmd::Snapshot(SnapshotCmd::Link {
            snapshot,
            dir,
            jobs,
        }) => {
            let s = Store::open(&store_path, None).pass()?;
            let snap = snapshot::resolve_snap(&s, &snapshot)?;
            let project = project_of(&store_path);
            let dir = match (dir, &project) {
                (Some(d), _) => d,
                (None, Some(root)) => {
                    let name = match s.bookmark(&snapshot) {
                        Ok(Some(_)) => snapshot.clone(),
                        _ => snapshot::snap8(&snap),
                    };
                    root.join(format!("{}{name}", xin_graph::results::VIEW_PREFIX))
                }
                (None, None) => {
                    return Err(err!(
                        "not a project store (<project>/.xin/store): name the directory"
                    ));
                }
            };
            snapshot::view(&s, &snap, &dir, project.as_deref(), jobs)?;
        }
        Cmd::Snapshot(SnapshotCmd::Diff { from, to }) => {
            let s = Store::open(&store_path, None).pass()?;
            snapshot::diff(
                &s,
                (&snapshot::resolve_snap(&s, &from)?, &from),
                (&snapshot::resolve_snap(&s, &to)?, &to),
            )?;
        }
        Cmd::Snapshot(SnapshotCmd::Bookmark {
            name,
            snapshot,
            delete,
            force,
        }) => {
            let s = Store::open(&store_path, None).pass()?;
            match (name, delete) {
                (None, _) => {
                    let b = s.bookmarks().pass()?;
                    if b.is_empty() {
                        println!("no bookmarks");
                        return Ok(ExitCode::SUCCESS);
                    }
                    // The first time it appeared in any working directory (D-68).
                    let mut built = std::collections::HashMap::new();
                    for e in s.all_history().pass()? {
                        built.entry(e.snap).or_insert(e.time_ms);
                    }
                    let when = |ms: Option<i64>| ms.map_or_else(|| "?".to_owned(), log::utc);
                    let mut rows = Vec::new();
                    for (n, id) in b {
                        rows.push(vec![
                            n.clone(),
                            when(s.bookmark_time_ms(&n).pass()?),
                            snapshot::snap8(&id),
                            when(built.get(&id).copied()),
                        ]);
                    }
                    snapshot::table(&["NAME", "SET (UTC)", "SNAPSHOT", "BUILT (UTC)"], &rows);
                }
                (Some(n), true) => {
                    if !s.delete_bookmark(&n).pass()? {
                        return Err(err!("no bookmark {n:?}"));
                    }
                    println!("deleted bookmark {n}");
                    if let Some(root) = project_of(&store_path) {
                        let dir = root.join(format!("{}{n}", xin_graph::results::VIEW_PREFIX));
                        if dir.exists() {
                            xin_graph::results::remove_view(&dir).pass()?;
                            println!("removed its view {}", dir.display());
                        }
                    }
                }
                (Some(n), false) => {
                    let id = snapshot::resolve_snap(&s, snapshot.as_deref().unwrap_or("HEAD"))?;
                    // Setting it to where it already points is a no-op, not a clash.
                    let old = s.bookmark(&n).pass()?;
                    if let Some(old) = old
                        && old != id
                        && !force
                    {
                        return Err(err!(
                            "bookmark {n} already exists (→ {}); use -f/--force to move it",
                            snapshot::snap8(&old)
                        ));
                    }
                    // Left alone when unchanged, so its time stays when it was set.
                    if old != Some(id) {
                        s.set_bookmark(&n, &id).pass()?;
                    }
                    println!("{n} → {}", snapshot::snap8(&id));
                    if let Some(root) = project_of(&store_path) {
                        let dir = root.join(format!("{}{n}", xin_graph::results::VIEW_PREFIX));
                        snapshot::view(&s, &id, &dir, Some(&root), false)?;
                    }
                }
            }
        }
        Cmd::Store(StoreCmd::Gc { sweep: true, .. }) => {
            let s = Store::open(&store_path, None).pass()?;
            let r = s.sweep_all_trash();
            println!(
                "swept {} trash entr{} ({})",
                r.removed,
                if r.removed == 1 { "y" } else { "ies" },
                human(r.bytes)
            );
            for (p, e) in &r.left {
                eprintln!("xin: could not remove {}: {e}", p.display());
            }
            if !r.left.is_empty() {
                eprintln!(
                    "xin: {} entr(ies) left: other users' trash needs root",
                    r.left.len()
                );
                return Ok(ExitCode::FAILURE);
            }
        }
        Cmd::Store(StoreCmd::Gc {
            dry_run,
            remove_ingested,
            days,
            verbose,
            stale_days,
            sweep: false,
        }) => {
            let s = Store::open(&store_path, None).pass()?;
            gc(
                &s,
                &store_path,
                &GcArgs {
                    dry_run,
                    remove_ingested,
                    days,
                    verbose,
                    stale_days,
                },
            )?;
        }
        Cmd::Lock(LockCmd::List { lock }) => {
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
        Cmd::Lock(LockCmd::Update { jobs, all, lock }) => {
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
        Cmd::Job(JobCmd::Log {
            what,
            stdout,
            stderr,
            list,
            snap,
            all,
            history,
            run,
        }) => {
            let s = Store::open(&store_path, None).pass()?;
            let snap = snap.map(|r| snapshot::resolve_snap(&s, &r)).transpose()?;
            let streams: &[&str] = match (stdout, stderr) {
                (true, _) => &["stdout"],
                (_, true) => &["stderr"],
                _ => &["stdout", "stderr"],
            };
            let found = log::log(
                &s,
                std::path::Path::new(xin_graph::results::RESULTS_DIR),
                &what,
                snap.as_ref(),
                streams,
                list,
                all,
                history,
                run,
            )?;
            return Ok(if found {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Cmd::Job(JobCmd::Accessed { what, paths }) => {
            let s = Store::open(&store_path, None).pass()?;
            let found = accessed::accessed(
                &s,
                std::path::Path::new(xin_graph::results::RESULTS_DIR),
                &what,
                paths,
            )?;
            return Ok(if found {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        Cmd::Store(StoreCmd::Init {
            path,
            shared,
            world,
        }) => {
            let path = path.unwrap_or(store_path.clone());
            let read = if world {
                xin_store::ReadPolicy::World
            } else {
                xin_store::ReadPolicy::Group
            };
            let s = Store::init(&path, InitOptions { read, shared }).pass()?;
            println!(
                "created {}store {} at {}",
                if shared { "shared " } else { "" },
                s.header().store_id,
                path.display()
            );
            if shared {
                let decl = xin_store::Value::object([
                    ("name", xin_store::Value::str("<name>")),
                    (
                        "path",
                        xin_store::Value::str(fs::canonicalize(&path).pass()?.to_string_lossy()),
                    ),
                    ("id", xin_store::Value::str(&s.header().store_id)),
                ]);
                print!(
                    "for a project's graph (`stores`):\n{}",
                    String::from_utf8_lossy(&decl.pretty())
                );
            }
        }
        Cmd::Store(StoreCmd::Attach) => reattach(&store_path)?,
        Cmd::Store(StoreCmd::Upgrade { path }) => {
            let path = path.unwrap_or(store_path.clone());
            let u = xin_store::store::upgrade(&path).pass()?;
            if u.from == xin_store::store::STORE_FORMAT {
                println!(
                    "{}: already of the current format ({})",
                    path.display(),
                    u.from
                );
            } else {
                println!(
                    "{}: upgraded from format {} to {}: {} manifest(s) have their tree in a file of their own",
                    path.display(),
                    u.from,
                    xin_store::store::STORE_FORMAT,
                    u.manifests
                );
            }
        }
        Cmd::Push { remote, jobs } => return push(&store_path, &remote, &jobs),
        Cmd::Store(StoreCmd::Receive) => {
            let s = Store::open(&store_path, None).pass()?;
            let out = std::io::BufWriter::new(std::io::stdout().lock());
            xin_remote::push::receive(&s, std::io::BufReader::new(std::io::stdin().lock()), out)
                .pass()?;
        }
        Cmd::Serve {
            store,
            listen,
            key,
            threads,
        } => {
            let key = xin_remote::SecretKey::load(&key).pass()?;
            let public = key.public();
            let s = Store::open(&store, None).pass()?;
            let server = xin_remote::Server::bind(&listen, s, key, threads).pass()?;
            eprintln!(
                "xin: serving {} on http://{} (key {public})",
                store.display(),
                server.addr().map_or(listen, |a| a.to_string())
            );
            server.run();
        }
        Cmd::Key(KeyCmd::Generate { name, out }) => {
            let k = xin_remote::SecretKey::generate(&name).pass()?;
            k.save(&out).pass()?;
            eprintln!(
                "xin: secret key written to {} (keep it there); its public key:",
                out.display()
            );
            println!("{}", k.public());
        }
        Cmd::Key(KeyCmd::Public { key }) => {
            println!("{}", xin_remote::SecretKey::load(&key).pass()?.public())
        }
        Cmd::Store(StoreCmd::List) => {
            let (root, graph) = project_graph(&store_path)?;
            println!("{:<16} {}", "(project)", store_path.display());
            for s in &graph.stores {
                let path = root.join(&s.path);
                let state = match Store::open(&path, s.id.as_deref()) {
                    Ok(o) if o.header().shared => "shared".to_owned(),
                    Ok(_) => "ok".to_owned(),
                    Err(e) => format!("unavailable: {e}"),
                };
                println!("{:<16} {}  ({state})", s.name, path.display());
            }
        }
        Cmd::Store(StoreCmd::Locations(cmd)) => return locations(&store_path, cmd),
        Cmd::Store(StoreCmd::Nix(StoreNixCmd::Archive { jobs, dry_run })) => {
            nix_archive(&store_path, &jobs, dry_run)?
        }
        Cmd::Store(StoreCmd::Roots { stale_days }) => {
            let s = Store::open(&store_path, None).pass()?;
            let roots = s.project_roots().pass()?;
            if roots.is_empty() {
                println!("no project roots");
            }
            let cutoff = jiff::Timestamp::now().as_second()
                - jiff::SignedDuration::from_hours(24 * stale_days).as_secs();
            for r in roots {
                let stale = r.updated < cutoff;
                println!(
                    "{}  {:>6} object(s)  updated {} UTC{}  uid {} on {}  {}",
                    r.project,
                    r.objects.len(),
                    log::utc(r.updated * 1000),
                    if stale { " (STALE)" } else { "" },
                    r.uid,
                    r.host,
                    String::from_utf8_lossy(&r.path)
                );
            }
        }
        Cmd::Store(StoreCmd::Prune {
            dry_run,
            yes,
            days,
            before,
            verbose,
            keep_pins,
        }) => {
            let s = Store::open(&store_path, None).pass()?;
            return prune_history(
                &s,
                &store_path,
                &PruneArgs {
                    dry_run,
                    yes,
                    days,
                    before,
                    verbose,
                    keep_pins,
                },
            );
        }
        Cmd::Store(StoreCmd::PrunedClone {
            dir,
            targets,
            snap,
            ingest_references,
        }) => {
            let s = Store::open(&store_path, None).pass()?;
            let snap = snap.map(|r| snapshot::resolve_snap(&s, &r)).transpose()?;
            prune::pruned_clone(
                &s,
                &store_path,
                &dir,
                &targets,
                snap.as_ref(),
                ingest_references,
            )?;
        }
        Cmd::Store(StoreCmd::Forget {
            what,
            dry_run,
            snap,
        }) => {
            let s = Store::open(&store_path, None).pass()?;
            let snap = snap.map(|r| snapshot::resolve_snap(&s, &r)).transpose()?;
            return forget::forget(&s, &what, snap.as_ref(), dry_run);
        }
        Cmd::Store(StoreCmd::Unroot { project }) => {
            let s = Store::open(&store_path, None).pass()?;
            let matching: Vec<_> = s
                .project_roots()
                .pass()?
                .into_iter()
                .filter(|r| r.project.starts_with(&project))
                .collect();
            match matching.as_slice() {
                [] => return Err(err!("no project root matches {project:?}")),
                [r] => {
                    s.remove_project_root(&r.project).pass()?;
                    println!(
                        "removed the root of project {} ({}, {} objects); the next `xin store gc` may collect them",
                        r.project,
                        String::from_utf8_lossy(&r.path),
                        r.objects.len()
                    );
                }
                _ => {
                    return Err(err!(
                        "{project:?} is ambiguous ({} projects)",
                        matching.len()
                    ));
                }
            }
        }
        Cmd::Store(StoreCmd::Rm { path, yes, force }) => {
            let path = path.unwrap_or(store_path.clone());
            let s = Store::open(&path, None).pass()?;
            let summary = format!(
                "store {} at {} ({} objects)",
                s.header().store_id,
                path.display(),
                s.object_count()
            );
            if !yes && !confirm(&format!("remove {summary}?"))? {
                println!("not removed");
                return Ok(ExitCode::FAILURE);
            }
            s.destroy(force).pass()?;
            println!("removed {summary}");
        }
        Cmd::Nix(NixCmd::Resolve {
            flake,
            attr,
            expr,
            lock,
        }) => {
            let s = Store::open(&store_path, None).pass()?;
            let spec = match &expr {
                Some(e) => NixSpec::expr(&flake, e),
                None => NixSpec::attr(&flake, attr.as_deref()),
            };
            let mut l = LockFile::load(&lock).pass()?;
            let r = xin_sandbox::resolve(&s, &mut l, &spec, None).pass()?;
            l.save().pass()?;
            eprintln!("{:?} ({})", r.how, r.locked);
            for p in &r.paths {
                println!("{p}");
            }
        }
        Cmd::Failed(FailedCmd::List) => {
            let s = Store::open(&store_path, None).pass()?;
            let all = s.list_failed().pass()?;
            if all.is_empty() {
                println!("no kept failures");
            }
            for (ih, _attempt, rel) in all {
                let why = failure_reason(&s, &ih, &rel).unwrap_or_else(|| "?".into());
                println!("{rel}  {why}");
            }
        }
        Cmd::Failed(FailedCmd::Gc { keep }) => {
            let s = Store::open(&store_path, None).pass()?;
            println!("removed {} failed attempt(s)", s.gc_failed(keep).pass()?);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// A job state `xin build -q` leaves out (D-78): a cache hit, or a leaf that was already
/// there (unchanged, pinned, in the store).
fn unremarkable(st: &xin_graph::Status) -> bool {
    use xin_graph::Status;
    match st {
        Status::Cached { from, .. } => from.is_none(),
        Status::Ingested { how, .. } => matches!(how, xin_store::Ingested::Cached),
        Status::Written { new, .. } => !new,
        Status::Referenced { how, .. } => matches!(how, xin_store::Referenced::Unchanged),
        Status::Resolved { how, .. } => matches!(
            how,
            xin_sandbox::nix::How::Pinned | xin_sandbox::nix::How::Unchanged
        ),
        Status::Fetched { how, from, .. } => {
            from.is_none() && matches!(how, xin_sandbox::fetch::How::Cached)
        }
        _ => false,
    }
}

/// What the graph program needs from the CLI (D-74, D-77): its IFD rounds, each a
/// `xin build -f <graph> xin-ifd`, a child of ours, in our cgroup scope; its output, marked;
/// xin's messages about it, coloured.
struct ProgramHost {
    store: Option<PathBuf>,
    /// The files the program read, as it said when it ended.
    loaded: xin_py::MadeFrom,
    /// Stops this run (`xin watch`, D-110): its children are registered there.
    stopper: Option<Arc<watch::Stopper>>,
}

impl ProgramHost {
    /// `xin build -f <graph> <export>`, a child of ours. Quiet (D-78): a round whose jobs are
    /// all cached is its header alone.
    fn build_export(&self, graph: &Path, export: &str) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| format!("can't find xin itself: {e}"))?;
        let mut cmd = Command::new(exe);
        if let Some(s) = &self.store {
            cmd.arg("--store").arg(s);
        }
        // Our status line stays ours: the child's output scrolls above it.
        cmd.args([
            "--color",
            style::child_arg(),
            "--no-status",
            "build",
            "--quiet",
            "-f",
        ])
        .arg(graph)
        .arg(export);
        // It ends with us: as a stop does, a SIGTERM (D-110). (The signal comes when the thread
        // that started it ends: this one, which waits for it.)
        // SAFETY: prctl(2) is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("can't run xin build: {e}"))?;
        if let Some(s) = &self.stopper {
            s.started(child.id(), libc::SIGTERM);
        }
        let st = child.wait();
        if let Some(s) = &self.stopper {
            s.ended(child.id());
            if s.asked() {
                return Err("stopped".into());
            }
        }
        match st {
            Ok(st) if st.success() => Ok(()),
            Ok(_) => Err("xin build failed (see above)".into()),
            Err(e) => Err(format!("can't wait for xin build: {e}")),
        }
    }
}

impl xin_py::Host for ProgramHost {
    fn ifd(&mut self, round: usize, jobs: &[&str], graph: &Path) -> Result<(), String> {
        println!(
            "{}",
            style::header(&format!(
                "--- IFD round {round}: building {}",
                jobs.join(", ")
            ))
        );
        self.build_export(graph, xin_py::IFD_EXPORT)
    }

    fn editor(&mut self, jobs: &[&str], graph: &Path) -> Result<(), String> {
        println!(
            "{}",
            style::header(&format!("--- for editors: building {}", jobs.join(", ")))
        );
        self.build_export(graph, xin_py::editor::EDITOR_EXPORT)
    }

    fn note(&mut self, text: &str) {
        println!("{text}");
    }

    fn output(&mut self, line: &str, _stderr: bool) {
        eprintln!("{}", style::program_line(line));
    }

    fn message(&mut self, level: xin_py::Level, text: &str) {
        eprintln!("{}", style::message(level, text));
    }

    fn loaded(&mut self, files: &xin_py::MadeFrom) {
        self.loaded = files.clone();
    }

    fn child(&mut self, pid: u32, running: bool) {
        if let Some(s) = &self.stopper {
            if running {
                s.started(pid, libc::SIGKILL)
            } else {
                s.ended(pid)
            }
        }
    }
}

/// Run the graph program at `program`, writing its graph next to it (D-74).
pub(crate) fn run_program(
    program: &Path,
    store: Option<&Path>,
) -> Result<xin_py::Evaluation, Report<xin_py::PyError>> {
    run_program_loaded(program, store, None).0
}

/// [`run_program`], and the files it read (also when it failed; at least the program), with
/// their fingerprints from before they were read (D-109).
/// `stopper` can stop it (D-110).
pub(crate) fn run_program_loaded(
    program: &Path,
    store: Option<&Path>,
    stopper: Option<Arc<watch::Stopper>>,
) -> (
    Result<xin_py::Evaluation, Report<xin_py::PyError>>,
    xin_py::MadeFrom,
) {
    let fp = xin_py::fingerprint(program);
    let mut host = ProgramHost {
        store: store.map(Path::to_owned),
        loaded: xin_py::MadeFrom::new(),
        stopper,
    };
    let r = std::env::current_exe()
        .pass()
        .and_then(|exe| xin_py::evaluate(program, &exe, &mut host));
    let mut loaded = host.loaded;
    if loaded.is_empty() {
        loaded.insert(
            fs::canonicalize(program).unwrap_or_else(|_| program.to_owned()),
            fp,
        );
    }
    if let Some(root) = program.parent() {
        remove_old_own_views(if root.as_os_str().is_empty() {
            Path::new(".")
        } else {
            root
        });
    }
    (r, loaded)
}

/// The views of xin's own exports from before D-112, in the project root: their links go, and
/// the directories that leaves empty.
fn remove_old_own_views(root: &Path) {
    for export in xin_graph::format::OWN_EXPORTS {
        for suffix in ["", "-live", "-partial"] {
            let dir = root.join(format!(
                "{}-{export}{suffix}",
                xin_graph::results::RESULTS_DIR
            ));
            if dir.is_dir()
                && let Err(e) = xin_graph::results::remove_view(&dir)
            {
                eprintln!("xin: can't remove the old view {}: {e}", dir.display());
            }
        }
    }
}

/// A graph read for `xin build` and `xin watch`: from the program, or the graph file.
pub(crate) struct Loaded {
    /// The graph file.
    pub file: PathBuf,
    pub text: String,
    /// The files the program was made from (none for a graph file).
    pub made_from: xin_py::MadeFrom,
    pub graph: xin_graph::Graph,
    pub target: xin_graph::Target,
}

/// Why a graph couldn't be read, and the files to watch for a fix.
pub(crate) struct NotLoaded {
    pub error: xin_store::Report<crate::error::CliError>,
    /// With their fingerprints from before they were read (D-109).
    pub watch: xin_py::MadeFrom,
}

impl NotLoaded {
    /// Say why (unless the graph program's error was shown already).
    pub fn report(&self) {
        if !matches!(
            self.error.downcast_ref::<xin_py::PyError>(),
            Some(xin_py::PyError::Reported(_))
        ) {
            eprintln!("{} {}", style::xin_error(), self.error);
            error::print_trace(&self.error);
        }
    }
}

/// Run the program (if `program`), read the graph file `file` and find `targets` in it.
pub(crate) fn load(
    program: Option<&Path>,
    file: &Path,
    store: Option<&Path>,
    targets: &[String],
) -> Result<Loaded, NotLoaded> {
    let fail =
        |error: xin_store::Report<crate::error::CliError>, watch: &xin_py::MadeFrom| NotLoaded {
            error,
            watch: watch.clone(),
        };
    let (file, text, made_from) = match program {
        Some(p) => {
            let (r, loaded) = run_program_loaded(p, store, None);
            let ev = r.map_err(|e| fail(passed(e), &loaded))?;
            let file = fs::canonicalize(p)
                .map_err(|e| fail(passed(e), &loaded))?
                .with_file_name("xin.json");
            (file, ev.text, ev.made_from)
        }
        None => {
            let read = xin_py::MadeFrom::from([(file.to_owned(), xin_py::fingerprint(file))]);
            let text = fs::read_to_string(file).map_err(|e| fail(passed(e), &read))?;
            (file.to_owned(), text, xin_py::MadeFrom::new())
        }
    };
    let watch = if made_from.is_empty() {
        xin_py::MadeFrom::from([(file.clone(), xin_py::fingerprint(&file))])
    } else {
        made_from.clone()
    };
    let graph =
        xin_graph::parse(&text).map_err(|e| fail(err!("{}: {e}", file.display()), &watch))?;
    // What this build targets (D-61): checked before anything runs.
    let target = graph
        .target(targets)
        .map_err(|e| fail(err!("{}: {e}", file.display()), &watch))?;
    Ok(Loaded {
        file,
        text,
        made_from,
        graph,
        target,
    })
}

fn init(dir: &Path) -> Res<ExitCode> {
    let r = xin_py::init::init(dir).pass()?;
    for l in &r.done {
        println!("{l}");
    }
    for w in &r.warnings {
        eprintln!("xin: {} {w}", style::warning());
    }
    let cd = if dir == Path::new(".") {
        String::new()
    } else {
        format!("cd {} && ", dir.display())
    };
    println!("next: {cd}xin build");
    Ok(ExitCode::SUCCESS)
}

/// `quiet`: `xin build -q` (D-78).
fn build(
    store: Option<PathBuf>,
    file: Option<&Path>,
    targets: &[String],
    budget: xin_graph::Budget,
    watching: bool,
    quiet: bool,
    show_status: bool,
) -> Res<ExitCode> {
    use xin_graph::Status;
    // D-74: the program if there is one, else the graph file.
    let file = match file {
        Some(f) => f.to_owned(),
        None if Path::new(xin_py::PROGRAM).exists() => PathBuf::from(xin_py::PROGRAM),
        None => PathBuf::from("xin.json"),
    };
    let program = file
        .extension()
        .is_some_and(|e| e == "py")
        .then(|| file.clone());
    // First: it may re-execute us in a delegated scope, where the program's IFD rounds run too.
    let sup = supervisor()?;
    // Ctrl-C stops cleanly from here on; a second one kills.
    interrupt::install();
    // What goes on now, on the terminal's last row (D-107).
    let status = statusbar::Status::new(watching);
    let bar = statusbar::Bar::start(
        &status,
        show_status,
        Some(sup.scope().to_owned()),
        budget.cpus.len(),
    );
    // Keys go with the status line: both need the terminal (Enter: what runs now).
    let keys = bar.as_ref().and_then(|_| keys::Keys::start(&status));
    let stop_hint = if keys.is_some() {
        "Enter: what runs now, ?: more keys, Ctrl-C to stop"
    } else {
        "Ctrl-C to stop"
    };
    let what = match &program {
        Some(p) => format!("{}, the files it loaded", p.display()),
        None => file.display().to_string(),
    };
    let watch_header = || {
        println!(
            "{}",
            style::header(&format!(
                "--- watching {what} and the sources of its ingest nodes ({stop_hint})"
            ))
        )
    };
    let mut header_shown = false;
    let loaded = match load(program.as_deref(), &file, store.as_deref(), targets) {
        Ok(l) => l,
        // `xin watch` starts with a broken program or graph file too: it waits for a fix.
        Err(e) if watching => {
            e.report();
            watch_header();
            header_shown = true;
            match watch::until_loaded(e.watch, &status, &mut || {
                load(program.as_deref(), &file, store.as_deref(), targets)
            })
            .pass()?
            {
                Some(l) => l,
                None => return Ok(ExitCode::from(130)),
            }
        }
        Err(e) => return Err(e.error),
    };
    let Loaded {
        file,
        text,
        made_from,
        graph,
        target,
    } = loaded;
    let file = file.as_path();
    let root = fs::canonicalize(file)
        .pass()?
        .parent()
        .expect("file has a parent")
        .to_owned();
    let store_arg = store.clone();
    let store = match store {
        Some(p) => Store::open(&p, None).pass()?,
        None => {
            let p = root.join(".xin/store");
            if p.join(xin_store::store::HEADER).exists() {
                Store::open(&p, None).pass()?
            } else if let Ok(to) = fs::read_link(&p) {
                // A clone (D-68) whose link no longer leads to its project's store.
                return Err(err!(
                    "{}: a clone's store link leads to {}, which is not a xin store; \
                     moved away from its project? point it at the project's .xin/store again",
                    p.display(),
                    to.display()
                ));
            } else {
                eprintln!("xin: creating the project store {}", p.display());
                fs::create_dir_all(&p).pass()?;
                xin_py::ignore_xin_dir(&root).pass()?;
                Store::init(&p, InitOptions::default()).pass()?
            }
        }
    };
    // A clone records where it is, so GC finds its result links (D-68).
    store.refresh_worktree_root(&root).pass()?;
    let attached = graph
        .open_stores(&root, &store)
        .wrap(|e| format!("{}: {e}", file.display()))?;
    for (name, s) in &attached {
        if !s.writable() {
            eprintln!(
                "xin: attached store {name} is read-only for you: what this project uses from it is not protected from its GC"
            );
        }
    }
    let remotes = graph.open_remotes(&xin_remote::default_marks_dir());
    let cx = xin_graph::Context {
        store: &store,
        sup: &sup,
        root: &root,
        lock: &root.join("xin.lock"),
        attached: &attached,
        remotes: &remotes,
        hosts: Some(&host_line),
        check: None,
        load: Some(&|l| status.load(l)),
        interrupt: Some(&interrupt::INTERRUPTED),
    };
    let is_remote = |s: &str| graph.remotes.iter().any(|r| r.name == s);
    let short = |id: &Id| id.digest.to_hex()[..12].to_owned();
    // A job's outputs: the hash for a single `out`, else `name=hash` each.
    let outs = |o: &std::collections::BTreeMap<String, Id>| match o.iter().collect::<Vec<_>>()[..] {
        [(name, oh)] if name == "out" => short(oh),
        ref all => all
            .iter()
            .map(|(n, oh)| format!("{n}={}", short(oh)))
            .collect::<Vec<_>>()
            .join(" "),
    };
    let lock_path = root.join("xin.lock");
    let read_lock = || fs::read(&lock_path).ok();
    let lock_before = read_lock();
    // The snapshot first: every job then started knows where it comes from (D-53).
    let (snap, _) = xin_graph::snapshot::begin(
        &store,
        &xin_graph::snapshot::SnapshotInput {
            graph: text.as_bytes(),
            lock_before: lock_before.as_deref(),
            targets,
            root: &root,
            sources: &graph.sources,
            leaves: Some(&target.leaves),
            ephemeral: &graph.ephemeral_jobs(),
        },
    )
    .pass()?;
    let mut watcher = match watching {
        true => {
            let program = program
                .as_ref()
                .map(|p| watch::Program::new(p.clone(), store_arg.clone(), &made_from));
            Some(
                watch::FileWatch::new(
                    file.to_owned(),
                    root.clone(),
                    &store,
                    targets.to_vec(),
                    text.clone(),
                    &graph,
                    program,
                )
                .pass()?
                .reporting_to(status.clone()),
            )
        }
        false => None,
    };
    if watching && !header_shown {
        watch_header();
    }
    let first = xin_graph::eval::Version {
        graph: std::sync::Arc::new(graph.clone()),
        snapshot: Some(snap),
        changed: Default::default(),
        targets: Some(target.jobs.clone()),
        linked: target.leaves.iter().map(|l| l.job.clone()).collect(),
    };
    let mut failed_nodes = 0;
    // The view of the version being evaluated, assembled as its jobs settle (D-60).
    let live: std::cell::RefCell<Option<xin_graph::results::Live>> = std::cell::RefCell::new(None);
    // The graph of the version being evaluated: where it declared its nodes, for FAILED lines.
    let current = std::cell::RefCell::new(first.graph.clone());
    // What each job gave before, to say when a job that ran gave the same outputs again.
    let before = std::cell::RefCell::new(snapshot::Before::new(&store));
    let result = xin_graph::eval::evaluate_versions(
        &cx,
        first,
        budget,
        watcher
            .as_mut()
            .map(|w| w as &mut dyn xin_graph::eval::Watch),
        &mut |id, st| {
            let line = match st {
                Status::Ingested { oh, how } => format!(
                    "ingested  {id}  {}{}",
                    short(oh),
                    match how {
                        xin_store::Ingested::Cached => " (unchanged)".to_owned(),
                        xin_store::Ingested::Copied => String::new(),
                        xin_store::Ingested::Glued { from } => format!(" (from store {from})"),
                    }
                ),
                Status::Written { oh, new } => format!(
                    "written   {id}  {}{}",
                    short(oh),
                    if *new { "" } else { " (unchanged)" }
                ),
                Status::Referenced { oh, how } => format!(
                    "referenced {id}  {}{}",
                    short(oh),
                    match how {
                        xin_store::Referenced::Unchanged => " (unchanged)",
                        xin_store::Referenced::Rehashed => " (re-read changed files; same content)",
                        xin_store::Referenced::Pinned => " (pinned in xin.lock)",
                    }
                ),
                Status::Resolved { path, how } => format!("nix       {id}  {path} ({how:?})"),
                Status::Fetched {
                    oh, how, pin, from, ..
                } => {
                    let pinned_now = from.is_none() && *how == xin_sandbox::fetch::How::Pinned;
                    let how = match (how, from) {
                        (_, Some(s)) => format!("from store {s}"),
                        (xin_sandbox::fetch::How::Cached, None) => "in store".to_owned(),
                        (xin_sandbox::fetch::How::Downloaded, None) => "downloaded".to_owned(),
                        (xin_sandbox::fetch::How::Pinned, None) => {
                            "downloaded, pinned in xin.lock".to_owned()
                        }
                    };
                    // D-111: a git fetch without a commit was just frozen at one: say which, and how
                    // to move on.
                    let frozen = match current.borrow().nodes.get(id) {
                        Some(xin_graph::Node::Fetch(xin_sandbox::fetch::FetchSpec::Git {
                            rev,
                            ..
                        })) if pinned_now => {
                            let what = rev.as_ref().map_or_else(
                                || "the default branch's head now".to_owned(),
                                |r| format!("what {r} names now"),
                            );
                            format!(
                                "\n          git without a commit: pinned to {}, {what}; \"xin lock update {}\" takes the newest",
                                &pin[..pin.len().min(12)],
                                xin_graph::shell_word(id)
                            )
                        }
                        _ => String::new(),
                    };
                    format!(
                        "fetched   {id}  {}  ({how}; {}){frozen}",
                        short(oh),
                        &pin[..pin.len().min(12)]
                    )
                }
                Status::Placed { into, .. } => {
                    format!("placed    {id}  (into store {})", store_label(into))
                }
                Status::Cached {
                    from: None,
                    outputs,
                    ..
                } => format!("cached    {id}  {}", outs(outputs)),
                Status::Cached {
                    from: Some(s),
                    outputs,
                    ..
                } if is_remote(s) => {
                    let here = outputs.values().all(|oh| store.available(oh));
                    format!(
                        "cached    {id}  {}  (on remote {s}{})",
                        outs(outputs),
                        if here { ", downloaded" } else { "" }
                    )
                }
                Status::Cached {
                    from: Some(s),
                    outputs,
                    ..
                } => format!("cached    {id}  {}  (from store {s})", outs(outputs)),
                Status::Built {
                    wall,
                    claim,
                    ih,
                    into,
                    outputs,
                    again_for,
                    ..
                } => {
                    let conflict = match claim {
                        xin_store::ClaimOutcome::Conflict { .. } => format!(
                            "  CONFLICT: differs from an earlier build of ih {}",
                            short(ih)
                        ),
                        _ => String::new(),
                    };
                    let into = into
                        .as_ref()
                        .map(|s| format!("  (into store {s})"))
                        .unwrap_or_default();
                    // An early cutoff as it happens: the job ran (its recipe is new) and gave what
                    // it gave the last time, so what uses it stays cached.
                    let same = match before.borrow_mut().outputs(id) {
                        // D-115: why an ephemeral job that counted as cached ran after all.
                        _ if again_for.is_some() && conflict.is_empty() => {
                            format!(
                                "  (ephemeral, its outputs were collected: {} needs them)",
                                again_for.as_deref().unwrap_or_default()
                            )
                        }
                        Some(prev) if conflict.is_empty() => {
                            let same: Vec<&str> = outputs
                                .iter()
                                .filter(|(n, oh)| {
                                    prev.get(*n).is_some_and(|p| *p == oh.to_string())
                                })
                                .map(|(n, _)| n.as_str())
                                .collect();
                            match (same.len(), outputs.len()) {
                                (0, _) => String::new(),
                                (k, n) if k == n && n == 1 => {
                                    "  (same output as before)".to_owned()
                                }
                                (k, n) if k == n => "  (same outputs as before)".to_owned(),
                                _ => format!("  (same as before: {})", same.join(", ")),
                            }
                        }
                        _ => String::new(),
                    };
                    format!(
                        "built     {id}  {}  {:.1}s{into}{same}{conflict}",
                        outs(outputs),
                        wall.as_secs_f64()
                    )
                }
                Status::Failed {
                    why,
                    ih,
                    kept,
                    record,
                } => {
                    // The job and where it was declared, then the error on lines of its own, under
                    // the job id (a command xin ran first, on one line), then where to look.
                    let why = why
                        .trim_end()
                        .lines()
                        .map(|l| {
                            if l.is_empty() {
                                String::new()
                            } else {
                                format!("          {l}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    // D-78: each command in double quotes, the job id shell-quoted in it.
                    let q = xin_graph::shell_word(id);
                    let enter = if kept.is_some() {
                        format!("    inspect: \"xin job enter {q}\"")
                    } else {
                        String::new()
                    };
                    // D-79: where its outputs are.
                    let outputs = match kept {
                        Some(rel) => format!("\n          outputs: {}", job::kept_dir(&store, rel)),
                        None => String::new(),
                    };
                    // Without an ih nothing ran (a nix node, an input that failed to resolve): no
                    // log or script to point to, the error above is all there is.
                    let hints = if ih.is_some() {
                        format!(
                            "\n          logs: \"xin job log {q}\"    script: \"xin job show {q}\"{enter}"
                        )
                    } else {
                        String::new()
                    };
                    // Where the graph program declared it: innermost call first.
                    let declared = current
                        .borrow()
                        .declared(id)
                        .map(|d| format!(" ({d})"))
                        .unwrap_or_default();
                    // The end of its stderr, which usually says what went wrong.
                    let tail = match record
                        .as_deref()
                        .and_then(|r| log::stderr_tail(&store, r, STDERR_TAIL))
                    {
                        Some((lines, more)) => format!(
                            "\n          stderr{}:\n{}",
                            if more {
                                format!(", last {} lines", lines.len())
                            } else {
                                String::new()
                            },
                            lines
                                .iter()
                                .map(|l| format!("          │ {l}"))
                                .collect::<Vec<_>>()
                                .join("\n")
                        ),
                        None => String::new(),
                    };
                    format!("FAILED    {id}{declared}\n{why}{tail}{outputs}{hints}")
                }
                Status::Blocked { ih } => format!(
                    "BLOCKED   {id}: conflicting realisations for ih {} (builds of the same inputs gave different outputs)",
                    short(ih)
                ),
                Status::Skipped { because } => {
                    let declared = current
                        .borrow()
                        .declared(id)
                        .map(|d| format!(" ({d})"))
                        .unwrap_or_default();
                    format!("skipped   {id}{declared}: {because}")
                }
                // Only a check (`xin check`) runs a pinned netbuild or fetch again to compare.
                Status::Differs { .. } => {
                    format!("DIFFERS   {id}: the network gave other content than its pin")
                }
                Status::Superseded { .. } => return,
            };
            status.settled(id, st);
            if !(quiet && unremarkable(st)) {
                println!("{}", style::status(&line));
            }
            // Its results can be looked at now, not only when the whole graph is done.
            if let Some(l) = live.borrow().as_ref()
                && let Err(e) = l.settled(&store, id, st)
            {
                eprintln!("xin: {id}: can't update {}/: {e}", l.dir().display());
            }
        },
        &mut |version, carried| {
            status.version_started();
            current.replace(version.graph.clone());
            before.borrow_mut().refresh();
            let mut live = live.borrow_mut();
            *live = None;
            let t = match version.graph.target(targets) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("xin: no result view: {e}");
                    return;
                }
            };
            match xin_graph::results::Live::start(&root, &store, &t, carried) {
                Ok(l) => *live = Some(l),
                Err(e) => eprintln!("xin: can't start {}-live/: {e}", t.view),
            }
        },
        &mut |version, eval| {
            let snap = version.snapshot.expect("the CLI writes snapshots");
            let lock_after = read_lock();
            if eval.interrupted {
                xin_graph::snapshot::finish(&store, &snap, lock_after.as_deref(), &eval).pass()?;
                let open: Vec<&str> = eval
                    .nodes
                    .iter()
                    .filter(|(_, s)| matches!(s, Status::Superseded { .. }))
                    .map(|(id, _)| id.as_str())
                    .collect();
                failed_nodes = eval
                    .nodes
                    .iter()
                    .filter(|(_, s)| !s.ok() && !matches!(s, Status::Superseded { .. }))
                    .count();
                println!(
                    "{}",
                    style::header(&format!(
                        "--- interrupted: {} of {} node(s) done, {failed_nodes} failed, {} not done; snapshot {}",
                        eval.nodes.len() - open.len(),
                        eval.nodes.len(),
                        open.len(),
                        snapshot::snap8(&snap)
                    ))
                );
                // What it interrupted: the running jobs it cancelled first, then what hadn't started.
                const SHOWN: usize = 20;
                let running = eval
                    .cancelled
                    .iter()
                    .map(|id| format!("    {id}  (was running: cancelled)"));
                let waiting = open
                    .iter()
                    .filter(|id| !eval.cancelled.iter().any(|c| c == *id))
                    .map(|id| format!("    {id}  (not started)"));
                let lines: Vec<String> = running.chain(waiting).collect();
                for l in lines.iter().take(SHOWN) {
                    println!("{l}");
                }
                if lines.len() > SHOWN {
                    println!(
                        "    … and {} more (xin snapshot show {})",
                        lines.len() - SHOWN,
                        snapshot::snap8(&snap)
                    );
                }
                return Ok(());
            }
            if eval.superseded {
                xin_graph::snapshot::finish(&store, &snap, lock_after.as_deref(), &eval).pass()?;
                let kept = eval
                    .nodes
                    .iter()
                    .filter(|(_, s)| matches!(s, Status::Superseded { .. }))
                    .count()
                    - eval.cancelled.len();
                let cancelled = match eval.cancelled.as_slice() {
                    [] => String::new(),
                    c => format!("; cancelled: {}", c.join(" ")),
                };
                println!(
                    "{}",
                    style::header(&format!(
                        "--- snapshot {} superseded ({kept} unfinished job(s) carried over{cancelled})",
                        snapshot::snap8(&snap)
                    ))
                );
                return Ok(());
            }
            refresh_roots(&store, &attached, &root, &version.graph);
            let view = match live.borrow_mut().take() {
                Some(l) => Some(
                    l.finish(&store, &eval)
                        .pass::<xin_store::StoreError>()
                        .pass()?,
                ),
                None => None,
            };
            xin_graph::snapshot::finish_with_view(
                &store,
                &snap,
                lock_after.as_deref(),
                &eval,
                view.as_ref(),
            )
            .pass()?;
            for (name, t) in &eval.transfers {
                let resumed = if t.resumed > 0 {
                    format!(", {} resumed", t.resumed)
                } else {
                    String::new()
                };
                println!(
                    "downloaded {} object(s), {} ({} transferred) from remote {name}{resumed}",
                    t.objects,
                    human(t.bytes),
                    human(t.received)
                );
            }
            for (name, m) in &eval.soft_misses {
                eprintln!("xin: remote {name} was down: {}", m.why);
                if !m.jobs.is_empty() {
                    eprintln!(
                        "xin: decided without it (it may have had them): {}",
                        m.jobs.join(" ")
                    );
                }
            }
            failed_nodes = eval.nodes.iter().filter(|(_, s)| !s.ok()).count();
            let failed = format!("{failed_nodes} failed");
            let failed = if failed_nodes > 0 {
                style::paint(style::Stream::Out, style::RED, &failed)
            } else {
                failed
            };
            if quiet && failed_nodes == 0 {
                return Ok(());
            }
            println!(
                "{} {} node(s), {failed}; snapshot {}",
                style::header("--- graph done:"),
                eval.nodes.len(),
                snapshot::snap8(&snap)
            );
            if let Some(v) = &view {
                let name = v
                    .dir
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                if v.complete() {
                    println!(
                        "    {name}/: {} entr{}",
                        v.linked,
                        if v.linked == 1 { "y" } else { "ies" }
                    );
                } else {
                    println!(
                        "    {name}/: {} of {} entries; left out:",
                        v.linked,
                        v.linked + v.missing.len()
                    );
                    const SHOWN: usize = 20;
                    for (at, why) in v.missing.iter().take(SHOWN) {
                        println!("      {at}: {why}");
                    }
                    if v.missing.len() > SHOWN {
                        println!(
                            "      … and {} more (xin snapshot show)",
                            v.missing.len() - SHOWN
                        );
                    }
                }
            }
            if watching {
                println!("{}", style::quiet("watching for changes"));
            }
            Ok(())
        },
    );
    // Register what we glued, also after an error: our temp roots end with this process.
    refresh_roots(&store, &attached, &root, &graph);
    drop(keys);
    drop(bar);
    result.pass()?;
    if interrupt::interrupted() {
        return Ok(ExitCode::from(130));
    }
    Ok(if failed_nodes == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// A line per fork host (D-91): when its prelude has run, or why its jobs run cold.
pub(crate) fn host_line(e: &xin_graph::hosts::HostEvent) {
    let cpus = if e.cpus > 1 {
        format!(" ({} cpus)", e.cpus)
    } else {
        String::new()
    };
    let line = match &e.what {
        xin_graph::hosts::HostWhat::Started(after) => format!(
            "host      {}{cpus}  started in {:.1}s",
            e.id,
            after.as_secs_f64()
        ),
        xin_graph::hosts::HostWhat::Unusable { why, stderr } => {
            let log = stderr
                .lines()
                .map(|l| format!("\n          {l}"))
                .collect::<String>();
            format!(
                "host      {}{cpus}  NOT USED: {why}; its jobs run cold{log}",
                e.id
            )
        }
    };
    println!("{}", style::status(&line));
}

/// Take over our delegated cgroup scope, re-executing via systemd-run if we're not in
/// one yet (D-32).
pub(crate) fn supervisor() -> Res<Supervisor> {
    match Supervisor::enter() {
        Ok(sup) => Ok(sup),
        Err(e)
            if matches!(e.current_context(), CgroupError::NotDelegated(_))
                && std::env::var_os("XIN_SCOPED").is_none() =>
        {
            let err = Command::new("systemd-run")
                .args(["--user", "--scope", "-p", "Delegate=yes", "-q"])
                .arg(std::env::current_exe().pass()?)
                .args(std::env::args_os().skip(1).collect::<Vec<OsString>>())
                .env("XIN_SCOPED", "1")
                .exec();
            Err(err!("could not re-execute via systemd-run: {err}"))
        }
        Err(e) => Err(passed(e)),
    }
}

fn confirm(question: &str) -> Res<bool> {
    if !std::io::stdin().is_terminal() {
        return Err(err!(
            "refusing without confirmation on a non-terminal; pass --yes"
        ));
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush().pass()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).pass()?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

/// The store-relative directory of a kept attempt (D-79), from what a person gives
/// `xin job enter`: its path as a build or `xin job show` prints it (anything ending in
/// `failed/<name>/<attempt>`), `failed/<name>` (its newest attempt), or an IH prefix (`ih_`
/// optional; the newest attempt of that IH).
pub(crate) fn resolve_attempt(s: &Store, which: &str) -> Res<String> {
    let all = s.list_failed().pass()?;
    let trimmed = which.trim_end_matches('/');
    let in_failed = trimmed
        .rfind("failed/")
        .filter(|&i| i == 0 || trimmed[..i].ends_with('/'))
        .map(|i| &trimmed[i + "failed/".len()..]);
    if let Some(rest) = in_failed {
        let (name, attempt) = rest
            .split_once('/')
            .map_or((rest, None), |(n, a)| (n, Some(a)));
        let dir = format!("failed/{name}/");
        let mut of_dir = all.iter().filter(|(_, _, rel)| rel.starts_with(&dir));
        return match attempt {
            Some(a) => of_dir
                .find(|(_, at, _)| at == a)
                .map(|(_, _, rel)| rel.clone()),
            None => of_dir.next_back().map(|(_, _, rel)| rel.clone()),
        }
        .ok_or_else(|| {
            err!("no failed attempt {which:?} (see `xin failed list`; deleted by `xin failed gc`?)")
        });
    }
    let prefix = which.strip_prefix("ih_").unwrap_or(which);
    let matching: Vec<_> = all
        .iter()
        .filter(|(ih, _, _)| ih.digest.to_hex().starts_with(prefix))
        .collect();
    let ihs: std::collections::BTreeSet<_> = matching.iter().map(|(ih, _, _)| ih).collect();
    match ihs.len() {
        0 => Err(err!(
            "no failed attempt matches {which:?} (see `xin failed list`)"
        )),
        1 => Ok(matching.last().expect("non-empty").2.clone()),
        n => Err(err!(
            "{which:?} is ambiguous ({n} jobs' attempts): give more of the ih"
        )),
    }
}

/// Status and detail from the execution record that kept this failure.
fn failure_reason(s: &Store, ih: &Id, rel: &str) -> Option<String> {
    let dir = s.root().join("x").join(ih.digest.sharded_path());
    for e in fs::read_dir(dir).ok()?.flatten() {
        let Ok(Value::Object(m)) = Value::decode_lenient(&fs::read(e.path()).ok()?) else {
            continue;
        };
        if m.get("failed") != Some(&Value::str(rel)) {
            continue;
        }
        let status = match m.get("status") {
            Some(Value::Str(x)) => x.clone(),
            _ => "?".into(),
        };
        return Some(match m.get("detail") {
            Some(Value::Str(d)) => format!("{status}: {d}"),
            Some(Value::Int(i)) => format!("{status} {i}"),
            _ => status,
        });
    }
    None
}

/// The project root of a store at `<root>/.xin/store`. In a clone, `.xin/store` is a symlink
/// to the project's store: its root is the clone, not where the link leads (D-68).
pub(crate) fn project_of(store: &std::path::Path) -> Option<PathBuf> {
    xin_graph::results::project_root(store)
}

pub(crate) fn human(bytes: u64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < units.len() {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", units[u])
    }
}

/// The project root of the project store at `store_path`, and its graph (`xin.json`),
/// which declares the project's other stores (D-42).
/// `xin push` (D-52).
fn push(store_path: &std::path::Path, remote: &str, jobs: &[String]) -> Res<ExitCode> {
    let (_, graph) = project_graph(store_path)?;
    let decl = graph
        .remotes
        .iter()
        .find(|r| r.name == remote)
        .with_context(|| format!("no remote {remote:?} in the graph's `remotes`"))?;
    let (host, path) = decl.ssh_target().with_context(|| {
        format!("remote {remote} has no `ssh` (`[user@]host:/path/of/its/store`)")
    })?;
    let project = Store::open(store_path, None).pass()?;
    let latest = xin_graph::locations::latest_results(&project).pass()?;
    let wanted: Vec<&String> = if jobs.is_empty() {
        graph
            .nodes
            .keys()
            .filter(|j| latest.contains_key(*j))
            .collect()
    } else {
        let mut wanted = Vec::new();
        for j in jobs {
            if xin_graph::glob::is_glob(j) {
                // Every job with a result that matches.
                let g = xin_graph::glob::Glob::new(j).map_err(|e| err!("{e}"))?;
                let found: Vec<&String> = latest.keys().filter(|id| g.matches(id)).collect();
                if found.is_empty() {
                    return Err(err!("{j}: matches no job with a result (build first)"));
                }
                wanted.extend(found);
            } else if latest.contains_key(j) {
                wanted.push(latest.get_key_value(j).expect("checked").0);
            } else {
                return Err(err!("{j}: no result to push (build it first)"));
            }
        }
        wanted.sort();
        wanted.dedup();
        wanted
    };
    let mut todo = Vec::new();
    for j in wanted {
        let (ih, outputs) = &latest[j];
        if outputs.values().all(|oh| project.available(oh)) {
            todo.push(xin_remote::PushJob {
                job: j.clone(),
                ih: *ih,
                outputs: outputs.clone(),
            });
        } else {
            eprintln!("xin: {j}: skipped, its outputs are not here (only on a remote?)");
        }
    }
    if todo.is_empty() {
        println!("nothing to push");
        return Ok(ExitCode::SUCCESS);
    }
    let ssh = std::env::var("XIN_SSH").unwrap_or_else(|_| "ssh".into());
    let mut ssh = ssh.split_whitespace();
    let program = ssh.next().context("XIN_SSH is empty")?;
    let quoted = format!("'{}'", path.replace('\'', r"'\''"));
    let mut child = Command::new(program)
        .args(ssh)
        .arg(host)
        .arg(format!("xin --store {quoted} store receive"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .wrap(|e| format!("running {program}: {e}"))?;
    let (r, w) = (
        child.stdout.take().expect("piped"),
        child.stdin.take().expect("piped"),
    );
    let pushed = xin_remote::push::send(
        &project,
        &todo,
        remote,
        std::io::BufReader::new(r),
        std::io::BufWriter::new(w),
    );
    let status = child.wait().pass()?;
    let pushed = pushed.wrap(|e| format!("pushing to {remote} ({host}:{path}): {e}"))?;
    if !status.success() {
        return Err(err!("{program} to {host} exited with {status}"));
    }
    let mut conflicts = 0;
    for (job, outcome) in &pushed.claims {
        if outcome == "conflict" {
            eprintln!("xin: {job}: CONFLICT: {remote} has a different result for the same inputs");
            conflicts += 1;
        }
    }
    println!(
        "pushed {} job(s) to {remote}: {} object(s), {} Nix path(s), {}",
        pushed.claims.len(),
        pushed.objects,
        pushed.nix,
        human(pushed.bytes)
    );
    Ok(if conflicts == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn project_graph(store_path: &std::path::Path) -> Res<(PathBuf, xin_graph::Graph)> {
    let root = project_of(store_path).with_context(|| {
        format!(
            "{}: not a project store (<project>/.xin/store)",
            store_path.display()
        )
    })?;
    let file = root.join("xin.json");
    let text = fs::read_to_string(&file).pass()?;
    let graph = xin_graph::parse(&text).wrap(|e| format!("{}: {e}", file.display()))?;
    Ok((root, graph))
}

/// Rewrite this project's root in each attached store (D-42). Failures are reported,
/// not fatal: the next build or gc tries again.
/// `xin store attach` (D-42, D-73): after the project or an attached store moved, re-register the Nix
/// GC roots of every store we can write, point broken glue stubs at the attached stores
/// that have their objects, and refresh the project's roots.
fn reattach(store_path: &std::path::Path) -> Res<()> {
    let project = Store::open(store_path, None).pass()?;
    let (root, graph) = project_graph(store_path)?;
    let attached = graph.open_stores(&root, &project).pass()?;
    let stores = std::iter::once(("(project)", &project))
        .chain(attached.iter().map(|(n, s)| (n.as_str(), s)));
    for (name, s) in stores {
        if !s.writable() {
            continue;
        }
        let done = xin_sandbox::nix::reregister_roots(s).pass()?;
        if !done.is_empty() {
            println!("{name}: re-registered {} Nix GC root(s)", done.len());
        }
    }
    for (name, s) in &attached {
        let n = project.repoint_glue(s).pass()?;
        if n > 0 {
            println!("{name}: repointed {n} glue stub(s)");
        }
    }
    refresh_roots(&project, &attached, &root, &graph);
    Ok(())
}

/// Rewrite this project's root in each of its stores (D-42): its stubs there, plus the
/// outputs of jobs the graph places there (D-43). Failures are reported, not fatal: the
/// next build or gc tries again. Returns (store, objects rooted) for the stores done.
fn refresh_roots(
    project: &Store,
    attached: &[(String, Store)],
    root: &std::path::Path,
    graph: &xin_graph::Graph,
) -> Vec<(String, usize)> {
    let mut done = Vec::new();
    for (name, s) in attached.iter().filter(|(_, s)| s.writable()) {
        let r = xin_graph::locations::wanted_in(project, graph, name)
            .map_err(|e| e.to_string())
            .and_then(|wanted| {
                project
                    .refresh_root_in(s, root, &wanted)
                    .map_err(|e| e.to_string())
            });
        match r {
            Ok(n) => done.push((name.clone(), n)),
            Err(e) => eprintln!("xin: could not register this project's root in store {name}: {e}"),
        }
    }
    done
}

/// Why a snapshot is kept, in words.
/// The program's `xin.retention` (D-116), from HEAD's graph; `None`: not declared (or no
/// HEAD, or a graph this xin can't read).
fn declared_retention(s: &Store) -> Option<xin_graph::format::RetentionDecl> {
    let head = s.head().ok()??;
    let snap = s.snapshot(&head).ok()?;
    let Value::Object(m) = snap else { return None };
    let Some(Value::Str(g)) = m.get("graph") else {
        return None;
    };
    let oh = Id::parse_as(xin_store::HashKind::Oh, g).ok()?;
    let text = fs::read_to_string(s.object_path(&oh)).ok()?;
    xin_graph::parse(&text).ok()?.retention
}

/// The declared retention, `--days` overriding its window.
fn retention_with(
    declared: Option<xin_graph::format::RetentionDecl>,
    days: Option<usize>,
) -> xin_store::Retention {
    let mut r = declared.map(|d| d.keep).unwrap_or_default();
    if days.is_some() {
        r.days = days;
    }
    r
}

/// `last 10, the days with changes of the last 30`, for a report.
fn retention_words(r: &xin_store::Retention) -> String {
    let mut w = vec![];
    match r.days {
        Some(d) => w.push(format!(
            "today, the last day with changes and {d} earlier ones"
        )),
        None => w.push("no days with changes".to_owned()),
    }
    if r.last > 0 {
        w.push(format!("the last {}", r.last));
    }
    if r.last_per_target > 0 {
        w.push(format!(
            "the last {} of each set of targets",
            r.last_per_target
        ));
    }
    w.join(", ")
}

fn keep_words(why: &[xin_store::Keep], r: &xin_store::Retention) -> String {
    why.iter()
        .map(|k| match k {
            xin_store::Keep::Last => format!("last {}", r.last),
            xin_store::Keep::LastOfTarget => format!("last {} of its targets", r.last_per_target),
            k => keep_word(*k).to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn keep_word(k: xin_store::Keep) -> &'static str {
    match k {
        xin_store::Keep::Head => "HEAD",
        xin_store::Keep::Bookmark => "bookmark",
        xin_store::Keep::Today => "today",
        xin_store::Keep::LastActiveDay => "last day with changes",
        xin_store::Keep::Earliest => "earliest of its day",
        xin_store::Keep::Median => "median of its day",
        xin_store::Keep::After => "after the cut-off",
        xin_store::Keep::View => "a result view",
        xin_store::Keep::Last | xin_store::Keep::LastOfTarget => "kept by retention",
    }
}

/// A local date or date and time (`2026-11-30`, `2026-11-30 14:00`) as Unix ms.
fn local_time_ms(s: &str) -> Res<i64> {
    let t = s.trim().replace(' ', "T");
    let dt = match t.parse::<jiff::civil::DateTime>() {
        Ok(dt) => dt,
        Err(_) => t
            .parse::<jiff::civil::Date>()
            .map_err(|_| {
                err!("{s:?}: not a date (2026-11-30) or a date and time (2026-11-30 14:00)")
            })?
            .to_datetime(jiff::civil::Time::midnight()),
    };
    Ok(jiff::tz::TimeZone::system()
        .to_timestamp(dt)
        .pass()?
        .as_millisecond())
}

/// The snapshots the result views of the project and its clones are named after
/// (`xin-results@<8 hex>/`; bookmarks are kept anyway).
fn view_snapshots(s: &Store, store_path: &std::path::Path) -> Res<Vec<Id>> {
    let mut roots: Vec<PathBuf> = project_of(store_path).into_iter().collect();
    roots.extend(s.worktrees().pass()?.into_iter().filter_map(|w| w.root));
    let all = s.all_history().pass()?;
    let mut out = vec![];
    for root in roots {
        let Ok(it) = fs::read_dir(&root) else {
            continue;
        };
        for e in it.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(hex) = name.strip_prefix(xin_graph::results::VIEW_PREFIX) else {
                continue;
            };
            if hex.len() >= 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                out.extend(
                    all.iter()
                        .filter(|h| h.snap.digest.to_hex().starts_with(hex))
                        .map(|h| h.snap),
                );
            }
        }
    }
    Ok(out)
}

/// `xin store prune` (D-105).
/// `xin store prune`'s options.
struct PruneArgs {
    dry_run: bool,
    yes: bool,
    days: Option<usize>,
    before: Option<String>,
    verbose: bool,
    /// Leave `xin.lock` as it is (D-113).
    keep_pins: bool,
}

fn prune_history(s: &Store, store_path: &std::path::Path, a: &PruneArgs) -> Res<ExitCode> {
    let PruneArgs {
        dry_run,
        yes,
        days,
        ref before,
        verbose,
        keep_pins,
    } = *a;
    let before = before.as_deref();
    let declared = declared_retention(s);
    let retention = retention_with(declared, days);
    let keep_pins = keep_pins || declared.is_some_and(|d| !d.prune_pins);
    let opts = xin_store::PruneOptions {
        dry_run: true,
        retention,
        before_ms: before.map(local_time_ms).transpose()?,
        keep: view_snapshots(s, store_path)?,
    };
    // First what it would do; then, confirmed, do it.
    let r = s.prune_history(&opts).pass()?;
    let would = "would be ";
    let span = match (r.pruned.first(), r.pruned.last()) {
        (Some((a, _)), Some((b, _))) => format!(" ({} to {} UTC)", log::utc(*a), log::utc(*b)),
        _ => String::new(),
    };
    println!(
        "snapshots: {} in the history, {} {would}pruned{span}, {} kept",
        r.snapshots,
        r.pruned.len(),
        r.kept.len()
    );
    if verbose {
        let all = s.all_history().pass()?;
        for e in all.iter().filter(|e| r.kept.contains_key(&e.snap)) {
            let why: Vec<xin_store::Keep> = r.kept[&e.snap].iter().copied().collect();
            println!(
                "  {} UTC  {}  {}",
                log::utc(e.time_ms),
                &e.snap.to_string()[..17],
                keep_words(&why, &retention)
            );
        }
    }
    let failed = match r.failed_records {
        0 => String::new(),
        n => format!(" ({n} of failed runs that later succeeded)"),
    };
    println!(
        "records:   {} execution record(s){failed} and {} recipe(s) {would}removed",
        r.records, r.recipes
    );
    println!(
        "logs:      {} {would}removed ({})",
        r.logs,
        human(r.log_bytes)
    );
    if r.attempts > 0 {
        println!("failed:    {} kept attempt(s) {would}removed", r.attempts);
    }
    // D-113: the pins only pruned snapshots used.
    let pins = match project_of(store_path)
        .map(|root| root.join("xin.lock"))
        .filter(|l| l.exists())
    {
        Some(_) if keep_pins => {
            println!("pins:      kept (--keep-pins)");
            None
        }
        Some(lock) => {
            let p = pins_to_prune(s, &lock, &r.kept)?;
            println!(
                "pins:      {} in xin.lock, {} {would}removed (used only by pruned snapshots)",
                p.of,
                p.gone.len()
            );
            if verbose {
                for (kind, jobs) in p.gone.values() {
                    println!("  {kind}  {jobs}");
                }
            }
            Some((lock, p))
        }
        None => None,
    };
    let no_pins = pins.as_ref().is_none_or(|(_, p)| p.gone.is_empty());
    if r.pruned.is_empty() && r.records == 0 && r.logs == 0 && r.attempts == 0 && no_pins {
        println!("nothing to prune");
        return Ok(ExitCode::SUCCESS);
    }
    if dry_run {
        return Ok(ExitCode::SUCCESS);
    }
    if !yes && !confirm("prune them? This can't be undone")? {
        println!("not pruned");
        return Ok(ExitCode::FAILURE);
    }
    let r = s
        .prune_history(&xin_store::PruneOptions {
            dry_run: false,
            ..opts
        })
        .pass()?;
    let mut forgot = 0;
    if let Some((lock, p)) = pins
        && !p.gone.is_empty()
    {
        let mut l = LockFile::load(&lock).pass()?;
        let keep: BTreeSet<Id> = l
            .entries()
            .map(|(k, _)| *k)
            .filter(|k| !p.gone.contains_key(k))
            .collect();
        forgot = l.retain_keys(&keep);
        l.save().pass()?;
    }
    println!(
        "pruned {} snapshot(s), {} record(s), {} log(s) ({}), {forgot} pin(s); `xin store gc` collects the objects only they needed",
        r.pruned.len(),
        r.records,
        r.logs,
        human(r.log_bytes)
    );
    Ok(ExitCode::SUCCESS)
}

/// The entries of a project's lock that only pruned snapshots used (D-113).
struct PinsToPrune {
    /// Entries in the lock.
    of: usize,
    /// Those to remove: their kind and the jobs that used them, for `-v`.
    gone: BTreeMap<Id, (String, String)>,
}

/// D-113: an entry of `lock` stays if a snapshot in `kept` used it (by its result's lock keys,
/// by job id for results from before those, by the lock it started with for one without a
/// result), or if it was pinned since the oldest kept snapshot.
fn pins_to_prune(
    s: &Store,
    lock: &Path,
    kept: &BTreeMap<Id, BTreeSet<xin_store::Keep>>,
) -> Res<PinsToPrune> {
    let l = LockFile::load(lock).pass()?;
    let mut used = xin_store::PinsUsed::default();
    for snap in kept.keys() {
        match s.snapshot_result(snap).pass()? {
            Some(xin_store::Value::Object(r)) => {
                if let Some(xin_store::Value::Object(js)) = r.get("jobs") {
                    used.add(&r, js);
                }
            }
            _ => {
                // Killed before it was done: every pin it started with.
                if let xin_store::Value::Object(rec) = s.snapshot_record(snap).pass()?
                    && let Some(xin_store::Value::Str(oh)) = rec.get("config_before")
                    && let Ok(oh) = Id::parse_as(xin_store::HashKind::Oh, oh)
                {
                    let before =
                        LockFile::parse(lock, &fs::read(s.object_path(&oh)).pass()?).pass()?;
                    used.keys.extend(before.entries().map(|(k, _)| *k));
                }
            }
        }
    }
    let oldest_s = s
        .all_history()
        .pass()?
        .iter()
        .filter(|h| kept.contains_key(&h.snap))
        .map(|h| h.time_ms / 1000)
        .min();
    let gone = l
        .entries()
        .filter(|(k, e)| !used.contains(k, e) && oldest_s.is_some_and(|t| e.first_pinned < t))
        .map(|(k, e)| {
            let kind = match &e.spec {
                xin_store::Value::Object(m) => match m.get("kind") {
                    Some(xin_store::Value::Str(k)) => k.clone(),
                    _ => "?".into(),
                },
                _ => "?".into(),
            };
            (
                *k,
                (
                    kind,
                    e.used_by.iter().cloned().collect::<Vec<_>>().join(", "),
                ),
            )
        })
        .collect();
    Ok(PinsToPrune {
        of: l.entries().count(),
        gone,
    })
}

struct GcArgs {
    dry_run: bool,
    remove_ingested: bool,
    days: Option<usize>,
    verbose: bool,
    stale_days: i64,
}

fn gc(s: &Store, store_path: &std::path::Path, a: &GcArgs) -> Res<()> {
    let GcArgs {
        dry_run,
        remove_ingested,
        days,
        verbose,
        stale_days,
    } = *a;
    // Every working directory's result links (D-55): the project's and its clones' (D-68).
    let mut extra_roots = Vec::new();
    match xin_graph::results::project_root(&fs::canonicalize(store_path).pass()?) {
        Some(root) => extra_roots.extend(xin_graph::results::linked_objects(&root).pass()?),
        None if s.header().shared => {}
        None => eprintln!(
            "xin: not a project store (<project>/.xin/store): no result view to keep alive"
        ),
    }
    for wt in s.worktrees().pass()? {
        let here = wt.root.as_ref().filter(|r| {
            fs::read_to_string(r.join(".xin").join(xin_store::history::WORKTREE_FILE))
                .is_ok_and(|id| id.trim() == wt.id)
        });
        match here {
            Some(root) => extra_roots.extend(xin_graph::results::linked_objects(root).pass()?),
            None => eprintln!(
                "xin: clone {} ({}) is gone: its HEAD and history are kept, its result links can't be read",
                wt.id,
                wt.root
                    .as_deref()
                    .map_or("no path recorded".into(), |p| p.display().to_string())
            ),
        }
    }
    let declared = declared_retention(s);
    let retention = retention_with(declared, days);
    if declared.is_some() || days.is_some() {
        println!("retention: {}", retention_words(&retention));
    }
    let r = s
        .gc(&xin_store::GcOptions {
            dry_run,
            remove_ingested,
            retention,
            extra_roots,
            stale_days,
            only: None,
        })
        .pass()?;
    let would = if dry_run { "would be " } else { "" };
    println!(
        "snapshots: {} in the history, keeping the outputs of {}",
        r.snapshots,
        r.kept.len()
    );
    if verbose {
        for (t, snap, why) in &r.kept {
            let what = if r.full.contains(snap) {
                "build closure"
            } else {
                "targets"
            };
            println!(
                "  {} UTC  {}  {} ({what})",
                log::utc(*t),
                &snap.to_string()[..17],
                keep_words(why, &retention)
            );
        }
    }
    println!(
        "objects:   {} live, {} {would}deleted ({})",
        r.live_objects,
        r.deleted.len(),
        human(r.freed_bytes())
    );
    if !r.dead_ingests.is_empty() {
        let total: u64 = r.dead_ingests.iter().map(|d| d.bytes).sum();
        if remove_ingested {
            println!("ingested data {would}deleted ({}):", human(total));
        } else {
            println!(
                "\nWARNING: {} ingested object(s) ({}) are no longer used, but were copied into the store:\n\
                 if their source has changed since, this is the only copy. Kept; --remove-ingested deletes them.",
                r.dead_ingests.len(),
                human(total)
            );
        }
        for d in &r.dead_ingests {
            let (path, first) = d
                .sources
                .iter()
                .max_by_key(|(_, t)| *t)
                .cloned()
                .unwrap_or_default();
            println!(
                "  {}  {:>9}  {} (ingested {} UTC{})",
                &d.oh.to_string()[..15],
                human(d.bytes),
                String::from_utf8_lossy(&path),
                log::utc(first * 1000),
                if d.sources.len() > 1 {
                    format!(", +{} more source(s)", d.sources.len() - 1)
                } else {
                    String::new()
                }
            );
        }
    }
    if !r.nix_released.is_empty() {
        println!(
            "nix roots: {} {would}released (`nix-collect-garbage` may then delete them):",
            r.nix_released.len()
        );
        for n in &r.nix_released {
            println!("  /nix/store/{n}");
        }
    }
    println!(
        "failed:    {} {}attempt(s) {would}removed",
        r.failed_removed,
        if s.header().shared { "of your " } else { "" }
    );
    if r.partials_removed > 0 {
        println!(
            "partial:   {} unfinished download(s) removed",
            r.partials_removed
        );
    }
    if !r.project_roots.is_empty() || r.temp_roots > 0 {
        let stale: Vec<_> = r.project_roots.iter().filter(|x| x.stale).collect();
        println!(
            "roots:     {} project(s) use this store, {} object(s) in use by running processes",
            r.project_roots.len(),
            r.temp_roots
        );
        if !stale.is_empty() {
            println!(
                "\n{} project root(s) not refreshed for {stale_days} days; still honoured. `xin store unroot <id>` drops one:",
                stale.len()
            );
            for x in stale {
                println!(
                    "  {}  {} object(s), updated {} UTC by uid {} on {}: {}",
                    x.root.project,
                    x.root.objects.len(),
                    log::utc(x.root.updated * 1000),
                    x.root.uid,
                    x.root.host,
                    String::from_utf8_lossy(&x.root.path)
                );
            }
        }
    }
    // A project store: tell the stores we use what we still need (dead stubs are gone).
    if project_of(store_path).is_some() && !dry_run {
        let (root, graph) = match project_graph(store_path) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("xin: can't refresh this project's roots in its other stores: {e}");
                return Ok(());
            }
        };
        let attached = graph.open_stores(&root, s).pass()?;
        for (name, n) in refresh_roots(s, &attached, &root, &graph) {
            println!("roots:     refreshed in store {name} ({n} object(s))");
        }
    }
    Ok(())
}

fn store_label(n: &Option<String>) -> String {
    n.clone().unwrap_or_else(|| "(project)".into())
}

/// `xin store locations verify|makeitso` (D-45).
/// `xin store nix archive` (D-106).
fn nix_archive(store_path: &std::path::Path, jobs: &[String], dry_run: bool) -> Res<()> {
    use xin_sandbox::nix_archive as na;
    let root = project_of(store_path)
        .context("`xin store nix archive` works on a project's store: run it in the project")?;
    let lock = xin_store::LockFile::load(&root.join("xin.lock")).pass()?;
    let nodes = na::pinned_nodes(&lock, &root, jobs).pass()?;
    if nodes.is_empty() {
        println!(
            "no nix nodes pinned in xin.lock{}",
            if jobs.is_empty() {
                ""
            } else {
                " for these jobs"
            }
        );
        return Ok(());
    }
    let store = Store::open(store_path, None).pass()?;
    let label = |n: &na::Pinned| {
        if n.used_by.is_empty() {
            n.describe()
        } else {
            n.used_by.iter().cloned().collect::<Vec<_>>().join(", ")
        }
    };
    let (mut already, mut failed) = (0, 0);
    for n in &nodes {
        let todo: Vec<&xin_store::NixPath> = n
            .paths
            .iter()
            .filter(|p| !matches!(store.nix_archive(p), Ok(Some(_))))
            .collect();
        already += n.paths.len() - todo.len();
        if todo.is_empty() {
            continue;
        }
        if dry_run {
            for p in todo {
                println!("would archive {}: {p}", label(n));
            }
            continue;
        }
        match na::archive(&store, n) {
            Ok(done) => {
                for a in done {
                    println!("archived {}: {}", label(n), a.path);
                    match &a.drv {
                        Some(d) => println!(
                            "  built by {}: {} derivation(s), {} download(s); {} flake source(s)",
                            d.basename(),
                            a.derivations,
                            a.fods,
                            a.sources
                        ),
                        None => println!(
                            "  no derivation makes it (a source or a written file); {} flake source(s)",
                            a.sources
                        ),
                    }
                    if a.copied > 0 {
                        println!(
                            "  copied {} Nix path(s), {}",
                            a.copied,
                            human(a.copied_bytes)
                        );
                    }
                }
            }
            Err(e) => {
                failed += 1;
                eprintln!("xin: archiving {} failed: {e}", label(n));
            }
        }
    }
    if already > 0 {
        println!("{already} path(s) already archived");
    }
    if failed > 0 {
        return Err(err!("{failed} nix node(s) not archived"));
    }
    Ok(())
}

fn locations(store_path: &std::path::Path, cmd: LocationsCmd) -> Res<ExitCode> {
    use xin_graph::locations as loc;
    let project = Store::open(store_path, None).pass()?;
    let (root, graph) = project_graph(store_path)?;
    let stores = graph.open_stores(&root, &project).pass()?;
    match cmd {
        LocationsCmd::Verify { all } => {
            let mut misplaced = 0;
            for l in loc::locations(&project, &stores, &graph).pass()? {
                let ok = l.placed() && !l.missing;
                misplaced += usize::from(!ok);
                if ok && !all {
                    continue;
                }
                let held: Vec<String> = l.holders.iter().map(store_label).collect();
                let extra = if l.extra().is_empty() {
                    String::new()
                } else {
                    "  (copies elsewhere)".into()
                };
                println!(
                    "{:<9} {}  wants {}  held by: {}{}{}",
                    if ok { "ok" } else { "MISPLACED" },
                    l.job,
                    store_label(&l.wanted),
                    if held.is_empty() {
                        "-".into()
                    } else {
                        held.join(", ")
                    },
                    if l.missing {
                        "  (outputs gone: rebuild)"
                    } else {
                        ""
                    },
                    extra
                );
            }
            if misplaced == 0 {
                println!("every job is where the graph wants it");
            }
            Ok(if misplaced == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        LocationsCmd::MakeItSo { remove } => {
            let done = loc::make_it_so(&project, &stores, &graph, remove).pass()?;
            for (job, st) in &done.placed {
                if let xin_graph::Status::Placed { from, into, .. } = st {
                    println!(
                        "placed    {job}  {} -> {}",
                        store_label(from),
                        store_label(into)
                    );
                }
            }
            for (job, why) in &done.skipped {
                eprintln!("skipped   {job}: {why}");
            }
            if done.unglued_local > 0 {
                println!(
                    "removed   {} local cop(ies) of results placed elsewhere",
                    done.unglued_local
                );
            }
            for (name, r) in &done.removed {
                match r {
                    Ok(r) => println!(
                        "removed   {} object(s) ({}) from {}; still in use there: kept",
                        r.deleted.len(),
                        human(r.freed_bytes()),
                        store_label(name)
                    ),
                    Err(e) => eprintln!("xin: can't remove from {}: {e}", store_label(name)),
                }
            }
            refresh_roots(&project, &stores, &root, &graph);
            if !done.placed.is_empty() {
                // Logged like a build: a snapshot of the moved jobs.
                let text = fs::read(root.join("xin.json")).pass()?;
                let lock = fs::read(root.join("xin.lock")).ok();
                let targets: Vec<String> = done.placed.iter().map(|(j, _)| j.clone()).collect();
                let eval = xin_graph::Evaluation {
                    nodes: done.placed,
                    ..Default::default()
                };
                let (snap, _) = xin_graph::snapshot::record(
                    &project,
                    &xin_graph::snapshot::SnapshotInput {
                        graph: &text,
                        lock_before: lock.as_deref(),
                        targets: &targets,
                        root: &root,
                        sources: &graph.sources,
                        leaves: None,
                        ephemeral: &graph.ephemeral_jobs(),
                    },
                    lock.as_deref(),
                    &eval,
                )
                .pass()?;
                println!("snapshot {}", snapshot::snap8(&snap));
            } else if done.skipped.is_empty() {
                println!("nothing to do: every job is where the graph wants it");
            }
            Ok(if done.skipped.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
    }
}

/// A duration on the command line: the graph's (`90s`, `90m`, `2h`, `1d`), or milliseconds
/// (`500ms`), which the graph doesn't take.
fn parse_duration(s: &str) -> Result<std::time::Duration, String> {
    let ms = s
        .trim()
        .strip_suffix("ms")
        .and_then(|n| n.trim().parse::<u64>().ok());
    match ms {
        Some(n) if n > 0 => Some(std::time::Duration::from_millis(n)),
        Some(_) => None,
        None => xin_graph::format::parse_duration(s),
    }
    .ok_or_else(|| format!("not a duration: {s} (e.g. 90m, 2h, 500ms)"))
}

fn parse_memory(s: &str) -> Result<u64, String> {
    xin_graph::format::parse_size(s).ok_or_else(|| format!("not a size: {s} (e.g. 512M, 16G)"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn durations_on_the_command_line() {
        use std::time::Duration;
        assert_eq!(parse_duration("2h"), Ok(Duration::from_secs(7200)));
        assert_eq!(parse_duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("500ms"), Ok(Duration::from_millis(500)));
        assert!(parse_duration("0ms").is_err());
        assert!(parse_duration("1.5s").is_err());
        assert!(parse_duration("ms").is_err());
    }

    #[test]
    fn cli_is_consistent() {
        Cli::command().debug_assert();
    }

    /// `xin build -q` leaves out what was already there, never what did something (D-78).
    #[test]
    fn quiet_leaves_out() {
        use xin_graph::Status;
        let ih = xin_store::Id::new(xin_store::HashKind::Ih, xin_store::Digest::of(b"x"));
        let cached = |from: Option<&str>| Status::Cached {
            ih,
            outputs: Default::default(),
            from: from.map(str::to_owned),
        };
        assert!(unremarkable(&cached(None)));
        assert!(!unremarkable(&cached(Some("shared"))));
        assert!(!unremarkable(&Status::Failed {
            why: "x".into(),
            ih: None,
            record: None,
            kept: None
        }));
        assert!(!unremarkable(&Status::Skipped {
            because: "x".into()
        }));
        assert!(!unremarkable(&Status::Blocked { ih }));
    }

    #[test]
    fn child_command_name() {
        assert!(
            Cli::command()
                .find_subcommand(xin_py::CHILD_COMMAND)
                .is_some()
        );
    }
}
