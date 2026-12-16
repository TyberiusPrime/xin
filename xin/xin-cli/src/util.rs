//! Small helpers the commands share: the delegated cgroup scope, confirmation, sizes and
//! durations on the command line.

use std::ffi::OsString;
use std::io::{BufRead, IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::process::Command;

use xin_sandbox::Supervisor;
use xin_sandbox::cgroup::CgroupError;
use xin_store::{Pass, passed};

use crate::{Res, err};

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

pub(crate) fn confirm(question: &str) -> Res<bool> {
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

/// A duration on the command line: the graph's (`90s`, `90m`, `2h`, `1d`), or milliseconds
/// (`500ms`), which the graph doesn't take.
pub(crate) fn parse_duration(s: &str) -> Result<std::time::Duration, String> {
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

pub(crate) fn parse_memory(s: &str) -> Result<u64, String> {
    xin_graph::format::parse_size(s).ok_or_else(|| format!("not a size: {s} (e.g. 512M, 16G)"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
