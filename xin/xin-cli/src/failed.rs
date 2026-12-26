//! `xin failed list|gc` (D-34, D-148): kept failed attempts; and finding one from what a person
//! gives `xin job enter` (D-79).

use std::process::ExitCode;

use clap::Subcommand;
use fs_err as fs;
use xin_store::{Ih, Pass, Store, Value};

use crate::context::Ctx;
use crate::{Res, err};

#[derive(Subcommand)]
pub(crate) enum FailedCmd {
    /// List kept failed attempts with their reason.
    List,
    /// Delete the kept failed attempts (in a shared store, your own).
    ///
    /// Only says how many it would delete, unless given --yes.
    Gc {
        /// Only show what would be deleted.
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// Delete them.
        #[arg(short, long)]
        yes: bool,
    },
}

/// `xin failed …`.
pub(crate) fn run(cx: &Ctx, cmd: FailedCmd) -> Res<ExitCode> {
    let s = match cmd {
        FailedCmd::List => cx.open_to_read()?,
        FailedCmd::Gc { .. } => cx.open()?,
    };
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
        FailedCmd::Gc { dry_run, yes } => {
            gc(&s, dry_run || !yes)?;
            if !dry_run && !yes {
                crate::util::dry_run_hint();
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `xin failed gc`, `xin store gc --failed` (D-148): delete the kept failed attempts.
pub(crate) fn gc(s: &Store, dry_run: bool) -> Res<()> {
    let n = s.gc_failed(dry_run).pass()?;
    println!(
        "failed:    {n} {}attempt(s) {}removed",
        if s.header().shared { "of your " } else { "" },
        if dry_run { "would be " } else { "" }
    );
    Ok(())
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
fn failure_reason(s: &Store, ih: &Ih, rel: &str) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A kept attempt, from each way to name it; the newest where several fit.
    #[test]
    fn an_attempt_by_path_directory_or_ih() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::init(&tmp.path().join("store"), Default::default()).unwrap();
        let ih = |start: &str| Ih::parse(&format!("ih_{start:0<64}")).unwrap();
        for (name, start, attempt) in [
            ("aa11", "aa11", "100-x"),
            ("aa11", "aa11", "200-y"),
            ("aa22", "aa22", "150-z"),
        ] {
            let dir = s.root().join("failed").join(name);
            fs::create_dir_all(dir.join(attempt)).unwrap();
            fs::write(dir.join("ih"), ih(start).to_string()).unwrap();
        }
        for (which, want) in [
            ("failed/aa11/100-x", "failed/aa11/100-x"),
            (
                "/some/failed/.xin/store/failed/aa11/100-x/",
                "failed/aa11/100-x",
            ),
            ("failed/aa11", "failed/aa11/200-y"),
            ("failed/aa22/", "failed/aa22/150-z"),
            ("ih_aa1", "failed/aa11/200-y"),
            ("aa2", "failed/aa22/150-z"),
        ] {
            assert_eq!(resolve_attempt(&s, which).unwrap(), want, "{which}");
        }
        for (which, why) in [
            ("failed/aa11/300-n", "no failed attempt"),
            ("failed/aa", "no failed attempt"),
            ("notfailed/aa11", "no failed attempt matches"),
            ("aa", "is ambiguous (2 jobs' attempts)"),
            ("bb", "no failed attempt matches"),
        ] {
            let e = resolve_attempt(&s, which).unwrap_err().to_string();
            assert!(e.contains(why), "{which}: {e}");
        }
    }

    /// The run that kept an attempt says why; other runs of the job don't.
    #[test]
    fn why_an_attempt_failed() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::init(&tmp.path().join("store"), Default::default()).unwrap();
        let ih = Ih::parse(&format!("ih_{:0<64}", "ab")).unwrap();
        for (rel, status, detail) in [
            ("failed/ab/1", "exit", Value::Int(3)),
            ("failed/ab/2", "timeout", Value::str("after 1s")),
            ("failed/ab/3", "oom", Value::Null),
        ] {
            let r = Value::object([
                ("failed", Value::str(rel)),
                ("status", Value::str(status)),
                ("detail", detail),
            ]);
            s.put_exec_record(&ih, &r).unwrap();
        }
        let why = |rel| failure_reason(&s, &ih, rel);
        assert_eq!(why("failed/ab/1").as_deref(), Some("exit 3"));
        assert_eq!(why("failed/ab/2").as_deref(), Some("timeout: after 1s"));
        assert_eq!(why("failed/ab/3").as_deref(), Some("oom"));
        assert_eq!(why("failed/ab/4"), None);
    }
}
