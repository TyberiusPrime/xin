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
