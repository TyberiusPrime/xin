//! `xin` command line. For now: store creation and inspecting failed builds.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use xin_sandbox::Supervisor;
use xin_sandbox::cgroup::CgroupError;
use xin_store::{InitOptions, Store, Value};

const USAGE: &str = "\
usage: xin [--store PATH] <command>

  store init [PATH]          create a store (default: .xin/store)
  failed list                list kept failed attempts
  failed gc [--keep N]       delete kept failures, keeping the newest N per job (default 0)
  failed enter ATTEMPT       re-enter the sandbox of a failed attempt with a shell;
                             ATTEMPT is failed/<ih>/<attempt> or a prefix of the ih
                             (then the newest attempt of that ih is used)";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("xin: {e}");
            ExitCode::FAILURE
        }
    }
}

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn run(mut args: Vec<String>) -> Res<ExitCode> {
    let mut store_path = PathBuf::from(".xin/store");
    if args.first().map(String::as_str) == Some("--store") {
        if args.len() < 2 {
            return Err("--store needs a path".into());
        }
        store_path = PathBuf::from(args.remove(1));
        args.remove(0);
    }
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["store", "init", rest @ ..] => {
            let path = rest.first().map_or(store_path, PathBuf::from);
            let s = Store::init(&path, InitOptions::default())?;
            println!("created store {} at {}", s.header().store_id, path.display());
        }
        ["failed", "list"] => {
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
        ["failed", "gc", rest @ ..] => {
            let keep = match rest {
                [] => 0,
                ["--keep", n] => n.parse()?,
                _ => return Err(USAGE.into()),
            };
            let s = Store::open(&store_path, None)?;
            println!("removed {} failed attempt(s)", s.gc_failed(keep)?);
        }
        ["failed", "enter", which] => {
            let sup = match Supervisor::enter() {
                Ok(sup) => sup,
                Err(CgroupError::NotDelegated(_)) if std::env::var_os("XIN_SCOPED").is_none() => {
                    // D-32: re-execute inside a delegated systemd scope.
                    let err = Command::new("systemd-run")
                        .args(["--user", "--scope", "-p", "Delegate=yes", "-q"])
                        .arg(std::env::current_exe()?)
                        .args(std::env::args_os().skip(1).collect::<Vec<OsString>>())
                        .env("XIN_SCOPED", "1")
                        .exec();
                    return Err(format!("could not re-execute via systemd-run: {err}").into());
                }
                Err(e) => return Err(e.into()),
            };
            let s = Store::open(&store_path, None)?;
            let attempt = resolve_attempt(&s, which)?;
            let status = xin_sandbox::enter_failed(&s, &sup, &attempt, None)?;
            return Ok(ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8));
        }
        _ => {
            eprintln!("{USAGE}");
            return Ok(ExitCode::from(2));
        }
    }
    Ok(ExitCode::SUCCESS)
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
fn failure_reason(s: &Store, ih: &xin_store::Id, rel: &str) -> Option<String> {
    let dir = s.root().join("x").join(ih.digest.sharded_path());
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let Ok(Value::Object(m)) = Value::decode_canonical(&std::fs::read(e.path()).ok()?) else { continue };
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
