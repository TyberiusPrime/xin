//! A failed job, through the `xin` binary: what `xin build` says about it, and its logs.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

use common::{project, text, xin};

#[test]
fn a_failed_job_shows_the_end_of_its_stderr() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[("short", "r1", "cat nope"), ("long", "r1", "seq 1 30 >&2; exit 1")]);
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    // All of a short stderr, under its own heading.
    assert!(out.contains("stderr:\n          │ cat: can't open 'nope': No such file or directory\n"), "{out}");
    // The end of a long one, saying it is the end.
    let long = &out[out.find("FAILED    long").expect(&out)..];
    assert!(long.contains("stderr, last 10 lines:\n          │ 21\n"), "{out}");
    assert!(long.contains("│ 30\n") && !long.contains("│ 20\n"), "{out}");
    assert!(long.contains("logs: \"xin job log 'long'\""), "{out}");
}

#[test]
fn the_log_of_every_version_of_a_job() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[("j", "r1", "echo first; cat $in_r > f")]);
    assert!(xin(dir, &["build"]).status.success());
    // A new version that fails: the snapshot's job is the failed one, with its own ih.
    project(dir, &[("j", "r1", "echo second; exit 1")]);
    assert!(!xin(dir, &["build"]).status.success());
    // Back to the first: cached, no new run.
    project(dir, &[("j", "r1", "echo first; cat $in_r > f")]);
    assert!(xin(dir, &["build"]).status.success());

    // Without --history: the runs of the current version only.
    let o = xin(dir, &["job", "log", "j", "--list"]);
    let now = String::from_utf8_lossy(&o.stderr).to_string();
    assert_eq!(now.lines().filter(|l| l.starts_with("run ")).count(), 1, "{now}");
    // With it: both versions' runs, oldest first, and the log of the literal last one.
    let o = xin(dir, &["job", "log", "j", "--history", "--stdout"]);
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(err.starts_with("j: 2 version(s) over the history\n"), "{err}");
    let runs: Vec<&str> = err.lines().filter(|l| l.starts_with("run ")).collect();
    assert!(runs.len() == 2 && runs[0].starts_with("run 1/2") && runs[1].contains("exit (1)"), "{err}");
    assert_eq!(String::from_utf8_lossy(&o.stdout), "second\n");
    // It takes a job id.
    let o = xin(dir, &["job", "log", "j:out", "--history"]);
    assert!(!o.status.success() && text(&o).contains("--history takes a job id"), "{}", text(&o));
}
