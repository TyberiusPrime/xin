//! `xin` command line. For now: store management and inspecting failed builds.

mod log;

use std::ffi::OsString;
use std::io::{BufRead, IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use clap::{Parser, Subcommand};
use fs_err as fs;
use xin_sandbox::{NixSpec, Supervisor};
use xin_sandbox::cgroup::CgroupError;
use xin_store::{Id, InitOptions, LockFile, Store, Value};

#[derive(Parser)]
#[command(name = "xin", version, about = "A scientific build & workflow system")]
struct Cli {
    /// The store to operate on [default: `.xin/store` in the project root (for
    /// `build`) or in the current directory].
    #[arg(long, global = true)]
    store: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Build a graph (D-36): ingest and resolve its leaves, build what isn't in the
    /// store yet, and link the outputs into `xin-results/<job id>/<output>`.
    Build {
        /// The graph file; its directory is the project root.
        #[arg(short, long, default_value = "xin.json")]
        file: PathBuf,
        /// Job ids to build (with what they need); default: all.
        targets: Vec<String>,
    },
    /// Show the runs behind an object or job, and their logs (D-37). Run list and
    /// headers go to stderr, the log itself to stdout.
    Log {
        /// `<job id>[:<output>]` (from xin-results/), or a hash prefix of an object or
        /// job (`oh_…`, `ih_…`, or bare hex).
        what: String,
        /// Show stdout instead of stderr.
        #[arg(long)]
        stdout: bool,
        /// Only list the runs.
        #[arg(long, short)]
        list: bool,
        /// Show the log of every run, not just the latest.
        #[arg(long, short)]
        all: bool,
    },
    /// Create and remove stores.
    #[command(subcommand)]
    Store(StoreCmd),
    /// Inspect kept failed builds (D-34).
    #[command(subcommand)]
    Failed(FailedCmd),
    /// Nix nodes (D-35).
    #[command(subcommand)]
    Nix(NixCmd),
}

#[derive(Subcommand)]
enum NixCmd {
    /// Resolve a flake attribute or an expression to Nix store paths: answer from the
    /// lock file if possible, otherwise evaluate, build and pin. Imports the result
    /// into the store (rooted).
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
enum StoreCmd {
    /// Create a store (at PATH, or at --store).
    Init { path: Option<PathBuf> },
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
enum FailedCmd {
    /// List kept failed attempts with their reason.
    List,
    /// Delete kept failures.
    Gc {
        /// Keep the newest N attempts per job.
        #[arg(long, default_value_t = 0)]
        keep: usize,
    },
    /// Re-enter the sandbox of a failed attempt with an interactive shell; its outputs
    /// are writable and the job's command is in /etc/xin/rerun.
    Enter {
        /// `failed/<ih>/<attempt>`, or a prefix of the ih (its newest attempt is used).
        attempt: String,
    },
}

pub(crate) type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("xin: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Res<ExitCode> {
    if let Cmd::Build { file, targets } = &cli.cmd {
        return build(cli.store.clone(), file, targets);
    }
    let store_path = cli.store.unwrap_or_else(|| PathBuf::from(".xin/store"));
    match cli.cmd {
        Cmd::Build { .. } => unreachable!("handled above"),
        Cmd::Log { what, stdout, list, all } => {
            let s = Store::open(&store_path, None)?;
            let found = log::log(&s, std::path::Path::new(xin_graph::results::RESULTS_DIR), &what, stdout, list, all)?;
            return Ok(if found { ExitCode::SUCCESS } else { ExitCode::FAILURE });
        }
        Cmd::Store(StoreCmd::Init { path }) => {
            let path = path.unwrap_or(store_path.clone());
            let s = Store::init(&path, InitOptions::default())?;
            println!("created store {} at {}", s.header().store_id, path.display());
        }
        Cmd::Store(StoreCmd::Rm { path, yes, force }) => {
            let path = path.unwrap_or(store_path.clone());
            let s = Store::open(&path, None)?;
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
            s.destroy(force)?;
            println!("removed {summary}");
        }
        Cmd::Nix(NixCmd::Resolve { flake, attr, expr, lock }) => {
            let s = Store::open(&store_path, None)?;
            let spec = match &expr {
                Some(e) => NixSpec::expr(&flake, e),
                None => NixSpec::attr(&flake, attr.as_deref()),
            };
            let mut l = LockFile::load(&lock)?;
            let r = xin_sandbox::resolve(&s, &mut l, &spec, None)?;
            l.save()?;
            eprintln!("{:?} ({})", r.how, r.locked);
            for p in &r.paths {
                println!("{p}");
            }
        }
        Cmd::Failed(FailedCmd::List) => {
            let s = Store::open(&store_path, None)?;
            let all = s.list_failed()?;
            if all.is_empty() {
                println!("no kept failures");
            }
            for (ih, _attempt, rel) in all {
                let why = failure_reason(&s, &ih, &rel).unwrap_or_else(|| "?".into());
                println!("{rel}  {why}");
            }
        }
        Cmd::Failed(FailedCmd::Gc { keep }) => {
            let s = Store::open(&store_path, None)?;
            println!("removed {} failed attempt(s)", s.gc_failed(keep)?);
        }
        Cmd::Failed(FailedCmd::Enter { attempt }) => {
            let sup = supervisor()?;
            let s = Store::open(&store_path, None)?;
            let attempt = resolve_attempt(&s, &attempt)?;
            let status = xin_sandbox::enter_failed(&s, &sup, &attempt, None)?;
            return Ok(ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn build(store: Option<PathBuf>, file: &std::path::Path, targets: &[String]) -> Res<ExitCode> {
    use xin_graph::Status;
    let text = fs::read_to_string(file)?;
    let graph = xin_graph::parse(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let root = fs::canonicalize(file)?.parent().expect("file has a parent").to_owned();
    let sup = supervisor()?;
    let store = match store {
        Some(p) => Store::open(&p, None)?,
        None => {
            let p = root.join(".xin/store");
            if p.join(xin_store::store::HEADER).exists() {
                Store::open(&p, None)?
            } else {
                eprintln!("xin: creating the project store {}", p.display());
                fs::create_dir_all(&p)?;
                Store::init(&p, InitOptions::default())?
            }
        }
    };
    let cx = xin_graph::Context {
        store: &store,
        sup: &sup,
        root: &root,
        lock: &root.join("xin.lock"),
    };
    let short = |id: &Id| id.digest.to_hex()[..12].to_owned();
    let eval = xin_graph::evaluate(&cx, &graph, targets, &mut |id, st| {
        let line = match st {
            Status::Ingested { oh, how } => format!("ingested  {id}  {}{}", short(oh), if *how == xin_store::Ingested::Cached { " (unchanged)" } else { "" }),
            Status::Resolved { path, how } => format!("nix       {id}  {path} ({how:?})"),
            Status::Cached { .. } => format!("cached    {id}"),
            Status::Built { wall, claim, ih, .. } => {
                let conflict = match claim {
                    xin_store::ClaimOutcome::Conflict { .. } => format!("  CONFLICT: differs from an earlier build of ih {}", short(ih)),
                    _ => String::new(),
                };
                format!("built     {id}  {:.1}s{conflict}", wall.as_secs_f64())
            }
            Status::Failed { why, kept, .. } => match kept {
                Some(k) => {
                    let ih = k.split('/').nth(1).map_or("", |h| &h[..12]);
                    format!("FAILED    {id}: {why}\n          logs: xin log ih_{ih}    inspect: xin failed enter {ih}")
                }
                None => format!("FAILED    {id}: {why}"),
            },
            Status::Blocked { ih } => format!("BLOCKED   {id}: conflicting realisations for ih {} (D-22)", short(ih)),
            Status::Skipped { because } => format!("skipped   {id}: {because}"),
        };
        println!("{line}");
    })?;
    let upd = xin_graph::results::update(&root, &store, &graph, &eval)?;
    let bad = eval.nodes.iter().filter(|(_, s)| !s.ok()).count();
    println!(
        "{} node(s), {} failed; {} result link(s) in {}/",
        eval.nodes.len(),
        bad,
        upd.linked,
        xin_graph::results::RESULTS_DIR
    );
    Ok(if bad == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

/// Take over our delegated cgroup scope, re-executing via systemd-run if we're not in
/// one yet (D-32).
fn supervisor() -> Res<Supervisor> {
    match Supervisor::enter() {
        Ok(sup) => Ok(sup),
        Err(CgroupError::NotDelegated(_)) if std::env::var_os("XIN_SCOPED").is_none() => {
            let err = Command::new("systemd-run")
                .args(["--user", "--scope", "-p", "Delegate=yes", "-q"])
                .arg(std::env::current_exe()?)
                .args(std::env::args_os().skip(1).collect::<Vec<OsString>>())
                .env("XIN_SCOPED", "1")
                .exec();
            Err(format!("could not re-execute via systemd-run: {err}").into())
        }
        Err(e) => Err(e.into()),
    }
}

fn confirm(question: &str) -> Res<bool> {
    if !std::io::stdin().is_terminal() {
        return Err("refusing without confirmation on a non-terminal; pass --yes".into());
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

/// `failed/<ih>/<attempt>` as given, or the newest attempt of the ih with this prefix.
fn resolve_attempt(s: &Store, which: &str) -> Res<String> {
    if which.starts_with("failed/") {
        return Ok(which.trim_end_matches('/').to_owned());
    }
    let prefix = which.strip_prefix("ih_").unwrap_or(which);
    let all = s.list_failed()?;
    let matching: Vec<_> = all.iter().filter(|(ih, _, _)| ih.digest.to_hex().starts_with(prefix)).collect();
    let ihs: std::collections::BTreeSet<_> = matching.iter().map(|(ih, _, _)| ih).collect();
    match ihs.len() {
        0 => Err(format!("no failed attempt matches {which:?}").into()),
        1 => Ok(matching.last().expect("non-empty").2.clone()),
        n => Err(format!("{which:?} is ambiguous ({n} jobs)").into()),
    }
}

/// Status and detail from the execution record that kept this failure.
fn failure_reason(s: &Store, ih: &Id, rel: &str) -> Option<String> {
    let dir = s.root().join("x").join(ih.digest.sharded_path());
    for e in fs::read_dir(dir).ok()?.flatten() {
        let Ok(Value::Object(m)) = Value::decode_canonical(&fs::read(e.path()).ok()?) else { continue };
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_is_consistent() {
        Cli::command().debug_assert();
    }
}
