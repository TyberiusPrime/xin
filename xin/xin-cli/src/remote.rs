//! Other machines: `xin serve` (D-48), `xin key` (signing keys), `xin push` (D-52).

use std::path::PathBuf;
use std::process::{Command, ExitCode};

use clap::Subcommand;
use clap_complete::engine::ArgValueCompleter;
use xin_store::{Pass, Store};

use crate::context::Ctx;
use crate::error::{Context, Wrap};
use crate::util::human;
use crate::{Res, complete, err};

/// `xin serve`'s arguments.
#[derive(clap::Args)]
pub(crate) struct ServeArgs {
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
}

#[derive(Subcommand)]
pub(crate) enum KeyCmd {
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

/// `xin push`'s arguments.
#[derive(clap::Args)]
pub(crate) struct PushArgs {
    /// One of the graph's `remotes`.
    #[arg(add = ArgValueCompleter::new(complete::remotes))]
    remote: String,
    /// Job ids or globs, quoted (`'align/*'`; default: every job with a result).
    #[arg(add = ArgValueCompleter::new(complete::jobs))]
    jobs: Vec<String>,
}

/// `xin serve` (D-48).
pub(crate) fn serve(a: ServeArgs) -> Res<ExitCode> {
    let ServeArgs {
        store,
        listen,
        key,
        threads,
    } = a;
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
    Ok(ExitCode::SUCCESS)
}

/// `xin key …`.
pub(crate) fn key(cmd: KeyCmd) -> Res<ExitCode> {
    match cmd {
        KeyCmd::Generate { name, out } => {
            let k = xin_remote::SecretKey::generate(&name).pass()?;
            k.save(&out).pass()?;
            eprintln!(
                "xin: secret key written to {} (keep it there); its public key:",
                out.display()
            );
            println!("{}", k.public());
        }
        KeyCmd::Public { key } => {
            println!("{}", xin_remote::SecretKey::load(&key).pass()?.public())
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `xin push` (D-52).
pub(crate) fn push(cx: &Ctx, a: PushArgs) -> Res<ExitCode> {
    let PushArgs { remote, jobs } = a;
    let remote = remote.as_str();
    let graph = cx.project()?.graph;
    let decl = graph
        .remotes
        .iter()
        .find(|r| r.name == remote)
        .with_context(|| format!("no remote {remote:?} in the graph's `remotes`"))?;
    let (host, path) = decl.ssh_target().with_context(|| {
        format!("remote {remote} has no `ssh` (`[user@]host:/path/of/its/store`)")
    })?;
    let project = cx.open()?;
    let latest = xin_graph::locations::latest_results(&project).pass()?;
    let wanted: Vec<&String> = if jobs.is_empty() {
        graph
            .nodes
            .keys()
            .filter(|j| latest.contains_key(*j))
            .collect()
    } else {
        let mut wanted = Vec::new();
        for j in &jobs {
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
