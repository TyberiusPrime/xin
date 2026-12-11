//! `xin check --cold <job>` (D-91): rebuild a job with a prelude without a fork host, and
//! compare its outputs with the run that made its result (usually forked). A difference is a
//! conflict, as for any rebuild that differs (D-4, D-22): its dependents wait until it is
//! acknowledged.

use std::process::ExitCode;

use fs_err as fs;
use xin_sandbox::{ForkHint, Hints, Limits, Status, Supervisor};
use xin_store::{ClaimOutcome, HashKind, Id, Store, Value};

use crate::Res;
use crate::snapshot::{jobs, latest_job, parse_id, snap8};

fn short(oh: &Id) -> String {
    oh.digest.to_hex()[..12].to_owned()
}

fn outs(o: &std::collections::BTreeMap<String, Id>) -> String {
    match o.iter().collect::<Vec<_>>()[..] {
        [(name, oh)] if name == "out" => short(oh),
        ref all => all
            .iter()
            .map(|(n, oh)| format!("{n}={}", short(oh)))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

pub fn cold(store: &Store, sup: &Supervisor, job: &str, snap: Option<&Id>) -> Res<ExitCode> {
    let q = xin_graph::shell_word(job);
    let (snap, entry) = match snap {
        Some(s) => match jobs(store, s)?.1.remove(job) {
            Some(j) => (*s, j),
            None => return Err(format!("{job} is not a job of snapshot {}", snap8(s)).into()),
        },
        None => latest_job(store, job)?.ok_or_else(|| {
            format!("{job}: not a job of any snapshot in the history (built yet?)")
        })?,
    };
    let get = |k: &str| match entry.get(k) {
        Some(Value::Str(s)) => s.as_str(),
        _ => "",
    };
    // Its node in that snapshot's graph: the prelude's parts, and its resources.
    let (m, _) = jobs(store, &snap)?;
    let graph = match m.get("graph") {
        Some(Value::Str(g)) => Id::parse_as(HashKind::Oh, g)?,
        _ => return Err(format!("snapshot {} has no graph", snap8(&snap)).into()),
    };
    let text = fs::read_to_string(store.object_path(&graph))?;
    let g = xin_graph::parse(&text).map_err(|e| {
        format!(
            "the graph of snapshot {} doesn't parse any more: {e}",
            snap8(&snap)
        )
    })?;
    let Some(xin_graph::Node::Build(b)) = g.nodes.get(job) else {
        return Err(format!("{job} is not a build job: nothing runs, nothing to check").into());
    };
    let Some(fork) = &b.fork else {
        return Err(format!(
            "{job} has no prelude: it always runs as it is (nothing to check cold)"
        )
        .into());
    };
    let Some(ih) = parse_id(HashKind::Ih, get("ih")) else {
        return Err(format!(
            "{job} has no recipe in snapshot {} (state {})",
            snap8(&snap),
            get("state")
        )
        .into());
    };
    if store.lookup(&ih)?.is_none() {
        return Err(format!(
            "{job} has no result to compare with (state {}): build it first",
            get("state")
        )
        .into());
    }
    let how = store
        .exec_records(&ih)?
        .into_iter()
        .rev()
        .find_map(|(_, r)| match r {
            Value::Object(r) => match r.get("fork") {
                Some(Value::Object(f)) => match f.get("outcome") {
                    Some(Value::Str(o)) => Some(o.clone()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_else(|| "not recorded".into());
    println!("check     {job}  rebuilding without a fork host (its latest run: {how})");

    let job_spec = xin_sandbox::stored_job(store, &ih)?;
    let all = xin_graph::Budget::detect().cpus;
    let cpus = match b.resources.cpus {
        xin_graph::Cpus::Count(n) => all.iter().copied().take(n).collect(),
        _ => all,
    };
    let hints = Hints {
        job_id: Some(job.to_owned()),
        group: Some(b.group(job)),
        limits: Limits {
            cpus,
            memory_bytes: b.resources.memory_bytes,
            pids: b.resources.pids,
        },
        walltime: b.resources.walltime,
        fork: Some(ForkHint {
            fork: fork.clone(),
            host: None,
            cold: Some("checked cold (xin check --cold)".into()),
        }),
        ..Hints::default()
    };
    let o = xin_sandbox::run_build(store, sup, &job_spec, &hints)?;
    match o.status {
        Status::Built {
            outputs,
            claim: ClaimOutcome::Same | ClaimOutcome::New,
        } => {
            println!(
                "same      {job}  {}  cold as before: its prelude doesn't change its result",
                outs(&outputs)
            );
            Ok(ExitCode::SUCCESS)
        }
        Status::Built {
            outputs,
            claim: ClaimOutcome::Conflict { canonical },
        } => {
            println!(
                "DIFFERS   {job}  before {}, cold {}\n          \
                 The prelude changes the result (it writes files, reads the body's inputs, or is \
                 nondeterministic), or the job is nondeterministic itself.\n          \
                 Recorded as a conflict: jobs that use it wait until it is acknowledged.\n          \
                 logs: \"xin job log {q} --all\"",
                outs(&canonical),
                outs(&outputs),
            );
            Ok(ExitCode::FAILURE)
        }
        Status::Failed(f) => {
            println!(
                "FAILED    {job}  cold: {}\n          logs: \"xin job log {q}\"",
                xin_graph::eval::describe_failure(&f)
            );
            Ok(ExitCode::FAILURE)
        }
    }
}
