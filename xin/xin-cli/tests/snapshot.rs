//! `xin snapshot diff` through the `xin` binary.
//!
//! Needs bubblewrap, a delegated cgroup scope and `XIN_BOOTSTRAP` (a static busybox), as the
//! sandbox tests do: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not available.

use std::path::Path;
use std::process::{Command, Output};

use fs_err as fs;

const XIN: &str = env!("CARGO_BIN_EXE_xin");

fn xin(dir: &Path, args: &[&str]) -> Output {
    Command::new(XIN).args(args).current_dir(dir).output().unwrap()
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

/// A project of build jobs `(id, input, script)` on a busybox base, with inputs `r1`, `r2`.
fn project(dir: &Path, jobs: &[(&str, &str, &str)]) {
    let bin = dir.join("base/bin");
    if !bin.exists() {
        fs::create_dir_all(&bin).unwrap();
        fs::copy(std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"), bin.join("busybox")).unwrap();
        for a in ["sh", "cat"] {
            fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
        }
    }
    let mut nodes = vec![r#""base": {"kind": "ingest", "drv": {"path": "base"}}"#.to_owned()];
    for (n, t) in [("r1", "one"), ("r2", "two")] {
        fs::write(dir.join(n), t).unwrap();
        nodes.push(format!(r#""{n}": {{"kind": "ingest", "drv": {{"path": "{n}"}}}}"#));
    }
    for (id, input, script) in jobs {
        nodes.push(format!(r#""{id}": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "{input}"}}, "script": "{script}"}}}}"#));
    }
    fs::write(dir.join("xin.json"), format!("{{\"xin\": 1, \"nodes\": {{{}}}}}", nodes.join(",\n"))).unwrap();
}

#[test]
fn a_renamed_job_is_one_line_in_a_diff() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("count", "r1", "cat $in_r > f"),
            ("gone", "r2", "cat $in_r > f"),
            // One recipe under two ids: renaming both can't be paired.
            ("twin/a", "r2", "cat $in_r $in_r > f"),
            ("twin/b", "r2", "cat $in_r $in_r > f"),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    project(
        dir,
        &[
            ("tally", "r1", "cat $in_r > f"),
            ("fresh", "r1", "cat $in_r $in_r $in_r > f"),
            ("pair/a", "r2", "cat $in_r $in_r > f"),
            ("pair/b", "r2", "cat $in_r $in_r > f"),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    let o = xin(dir, &["snapshot", "diff", "HEAD~1", "HEAD"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let lines: Vec<&str> = out.lines().collect();
    let has = |sign: &str, id: &str| lines.iter().any(|l| l.starts_with(sign) && l[2..].split_whitespace().next() == Some(id));
    assert!(lines.iter().any(|l| l.starts_with("~ tally") && l.contains("renamed from count")), "{out}");
    assert!(!has("-", "count") && !has("+", "tally"), "{out}");
    assert!(has("-", "gone") && has("+", "fresh"), "{out}");
    for id in ["twin/a", "twin/b"] {
        assert!(has("-", id), "{out}");
    }
    for id in ["pair/a", "pair/b"] {
        assert!(has("+", id), "{out}");
    }
}

/// What the shell gets on a Tab: `xin` asked as fish asks it (`COMPLETE=fish xin -- <words>`).
fn complete(dir: &Path, words: &[&str]) -> Vec<String> {
    let o = Command::new(XIN).env("COMPLETE", "fish").arg("--").arg("xin").args(words).current_dir(dir).output().unwrap();
    assert!(o.status.success(), "{}", text(&o));
    String::from_utf8_lossy(&o.stdout).lines().map(str::to_owned).collect()
}

#[test]
fn tab_completes_job_ids_and_snapshots_from_the_store() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[("count", "r1", "cat $in_r > f"), ("qc/a", "r1", "cat $in_r $in_r > f"), ("qc/b", "r2", "cat $in_r > f")]);
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    // One level at a time, each job with its state in the latest build.
    let got = complete(dir, &["job", "log", ""]);
    assert!(got.contains(&"count\tbuilt".to_owned()), "{got:?}");
    assert!(got.contains(&"qc/\t2 jobs".to_owned()), "{got:?}");
    assert!(!got.iter().any(|l| l.starts_with("qc/a")), "{got:?}");
    assert_eq!(complete(dir, &["job", "log", "qc/"]), ["qc/a\tbuilt", "qc/b\tbuilt"]);
    // A job's outputs after a colon.
    assert_eq!(complete(dir, &["job", "log", "count:"]), ["count:out\toutput"]);
    // Snapshots: HEAD and the ones before it, with hash and time.
    let snaps = complete(dir, &["check", "--snapshot", "HEAD"]);
    assert!(snaps.first().is_some_and(|l| l.starts_with("HEAD\t")), "{snaps:?}");
    // Asking leaves nothing behind in the store (no lease).
    assert_eq!(fs::read_dir(dir.join(".xin/store/roots/tmp")).unwrap().count(), 0);
}
