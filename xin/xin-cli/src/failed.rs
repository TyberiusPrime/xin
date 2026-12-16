//! `xin failed list|gc` (D-34): kept failed attempts; and finding one from what a person
//! gives `xin job enter` (D-79).

use std::process::ExitCode;

use clap::Subcommand;
use fs_err as fs;
use xin_store::{Id, Pass, Store, Value};

use crate::context::Ctx;
use crate::{Res, err};

#[derive(Subcommand)]
pub(crate) enum FailedCmd {
    /// List kept failed attempts with their reason.
    List,
    /// Delete kept failures.
    Gc {
        /// Keep the newest N attempts per job.
        #[arg(long, default_value_t = 0)]
        keep: usize,
    },
}

/// `xin failed …`.
pub(crate) fn run(cx: &Ctx, cmd: FailedCmd) -> Res<ExitCode> {
    let s = cx.open()?;
    match cmd {
        FailedCmd::List => {
            let all = s.list_failed().pass()?;
            if all.is_empty() {
                println!("no kept failures");
            }
            for (ih, _attempt, rel) in all {
                let why = failure_reason(&s, &ih, &rel).unwrap_or_else(|| "?".into());
                println!("{rel}  {why}");
            }
        }
        FailedCmd::Gc { keep } => {
            println!("removed {} failed attempt(s)", s.gc_failed(keep).pass()?);
        }
    }
    Ok(ExitCode::SUCCESS)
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
