//! `xin` command line: the commands (`Cmd`), each group in a module of its own; what they
//! start from (the store, the project, its lock file) is in `context.rs`.

mod accessed;
mod build;
mod check;
mod complete;
mod context;
mod error;
mod externs;
mod failed;
mod fence;
mod format;
mod impure;
mod interrupt;
mod job;
mod job_diff;
mod keys;
mod lock;
mod log;
mod plan;
mod program;
mod remote;
mod snapshot;
mod statusbar;
mod store;
mod style;
mod suggest;
mod util;
mod watch;
mod workers;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand};

use crate::context::Ctx;
pub(crate) use error::Res;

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
    /// No status line at the bottom of the terminal (`build`, `watch`, `check`).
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
    /// What the program reads with `await xin.read…` is built, nothing else: each batch of
    /// reads with a `xin build` of its own, one after the other.
    Eval {
        /// The graph program [default: `xinfile.py`].
        #[arg(short, long, default_value = xin_py::PROGRAM)]
        file: PathBuf,
        /// Run it under Python's profiler: show where its time went, and write the
        /// statistics to `.xin/profile.pstats`.
        #[arg(long)]
        profile: bool,
    },
    /// Internal: the graph program's sandboxed child (D-74).
    #[command(name = "py-child", hide = true)]
    PyChild {
        project: PathBuf,
        program: PathBuf,
        #[arg(long)]
        stubs: bool,
        #[arg(long)]
        profile: bool,
        #[arg(long)]
        nested: Option<String>,
    },
    // D-36, D-60, D-61
    /// Build a graph, and link the target export's results.
    ///
    /// Ingest and resolve its leaves, build what isn't in the store yet, and assemble the target
    /// export's view: live in `<view>-live/`, then `<view>/` if every entry is there, else
    /// `<view>-partial/`.
    Build(build::BuildArgs),
    // D-53
    /// Build, then rebuild whenever the graph or a source changes.
    ///
    /// When the graph program (or a file it loaded), the graph file or an ingest node's source
    /// changes, take the new version at once. Jobs
    /// whose recipe and inputs are unchanged keep running; running jobs that are no longer wanted
    /// are cancelled. Every version is a snapshot.
    Watch(build::WatchArgs),
    // D-197
    /// Run impure jobs: those that need a GPU or something else of this machine.
    ///
    /// A build of these jobs that runs the impure ones among them, one at a time; like
    /// `xin build <jobs> --run <jobs>`. A job that has its result is not run again: `xin lock update
    /// <job>` forgets the result. `xin job impure` shows what each would do.
    Run(build::RunArgs),
    /// One job: what it is, its logs, a shell in its sandbox, what it used, its history.
    #[command(subcommand)]
    Job(job::JobCmd),
    // D-93
    /// Run jobs again and compare their outputs with their result (reproducibility).
    ///
    /// The jobs reproduced least go first, and one of each group before the rest of it. Each
    /// job is run until its result was reproduced `--times` times; an interrupted check goes on
    /// next time. Different outputs are a conflict: the jobs that use it wait until the job is
    /// made deterministic. `xin check report`: how far a tree is checked; `xin job diff
    /// <job> --conflict`: which files differ.
    Check(Box<check::CheckArgs>),
    // D-72
    /// Snapshots (every build is one): list, show, diff, link, clone, bookmark.
    #[command(subcommand, visible_alias = "snap")]
    Snapshot(snapshot::SnapshotCmd),
    // D-23
    /// Inspect and update the lock file (TOFU pins).
    #[command(subcommand)]
    Lock(lock::LockCmd),
    /// Stores: create, remove, collect garbage, clone, attach, upgrade.
    #[command(subcommand)]
    Store(store::StoreCmd),
    // D-34
    /// Inspect kept failed builds.
    #[command(subcommand)]
    Failed(failed::FailedCmd),
    // D-48
    /// Serve a store to other machines: signed lookups.
    ///
    /// Plain HTTP; put TLS and access control in front of it.
    Serve(remote::ServeArgs),
    // D-48
    /// Signing keys.
    #[command(subcommand)]
    Key(remote::KeyCmd),
    // D-52
    /// Copy jobs' latest results into a remote's store over ssh.
    ///
    /// Copies their runtime closure, the Nix paths it references (as copies), recipes and claims.
    /// The remote needs `ssh` in the graph and `xin` on its PATH; `XIN_SSH` replaces the ssh
    /// command.
    Push(remote::PushArgs),
    // D-211
    /// The other end of `xin build --on`: what runs on a worker.
    #[command(subcommand)]
    Worker(workers::WorkerCmd),
}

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
    let show_status = !cli.no_status;
    let cx = Ctx::new(cli.store);
    match cli.cmd {
        Cmd::Init { dir } => build::init(&dir),
        Cmd::Eval { file, profile } => build::eval(&cx, &file, profile),
        Cmd::PyChild {
            project,
            program,
            stubs,
            profile,
            nested,
        } => xin_py::child(&project, &program, stubs, profile, nested.as_deref()),
        Cmd::Build(a) => build::build(&cx, a, show_status),
        Cmd::Watch(a) => build::watch(&cx, a, show_status),
        Cmd::Run(a) => build::run_impure(&cx, a, show_status),
        Cmd::Job(c) => job::run(&cx, c),
        Cmd::Check(c) => check::cmd(&cx, *c, show_status),
        Cmd::Snapshot(c) => snapshot::run(&cx, c),
        Cmd::Lock(c) => lock::run(&cx, c),
        Cmd::Store(c) => store::run(&cx, c),
        Cmd::Failed(c) => failed::run(&cx, c),
        Cmd::Serve(a) => remote::serve(a),
        Cmd::Key(c) => remote::key(c),
        Cmd::Push(a) => remote::push(&cx, a),
        Cmd::Worker(c) => workers::run(c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_is_consistent() {
        Cli::command().debug_assert();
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
