//! `xin job log`: which runs it lists, how it numbers and names them, and what it says of
//! what has no log.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

use std::path::Path;

use common::{project, text, xin};
use fs_err as fs;

/// Run `xin`, which must succeed or not as told: stdout, stderr.
fn run(dir: &Path, success: bool, args: &[&str]) -> (String, String) {
    let o = xin(dir, args);
    assert_eq!(o.status.success(), success, "{args:?}: {}", text(&o));
    (
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

/// The runs listed on stderr, without their usage: `run 1/2`, status, job.
fn listed(err: &str) -> Vec<String> {
    err.lines()
        .filter(|l| l.starts_with("run"))
        .map(|l| {
            let parts: Vec<&str> = l
                .split("  ")
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .collect();
            let at = parts.iter().position(|p| p.starts_with("job ")).unwrap();
            [parts[0], parts[at - 1], parts[at]].join(", ")
        })
        .collect()
}

#[test]
fn runs_are_numbered_and_named() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // Two versions, the first one failing.
    project(dir, &[("j", "r1", "echo one; exit 3")]);
    run(dir, false, &["build"]);
    project(dir, &[("j", "r1", "echo two; echo err >&2; echo > f")]);
    run(dir, true, &["build"]);

    let (out, err) = run(dir, true, &["job", "log", "j", "--all"]);
    assert_eq!(out, "one\ntwo\nerr\n");
    assert_eq!(
        listed(&err),
        ["run 1/2, exit (3), job j", "run 2/2, ok, job j"]
    );
    let heads: Vec<&str> = err.lines().filter(|l| l.starts_with("──")).collect();
    assert_eq!(
        heads,
        [
            "── stdout of run 1/2 ──",
            "── stderr of run 1/2 (empty) ──",
            "── stdout of run 2/2 ──",
            "── stderr of run 2/2 ──",
        ]
    );
    let (out, err) = run(dir, true, &["job", "log", "j", "--run", "1"]);
    assert!(
        out == "one\n" && err.contains("── stdout of run 1/2 ──") && err.contains("run 1/2 used "),
        "{err}"
    );
    for n in ["0", "3"] {
        let (_, err) = run(dir, false, &["job", "log", "j", "--run", n]);
        assert!(err.contains("numbered 1 to 2"), "{err}");
    }
    // Plain: the current version's, without numbers.
    let (out, err) = run(dir, true, &["job", "log", "j"]);
    assert!(
        out == "two\nerr\n" && err.contains("── stdout of the latest run ──"),
        "{err}"
    );
    assert_eq!(listed(&err), ["run, ok, job j"]);
    let (_, err) = run(dir, false, &["job", "log", "nope", "--list"]);
    assert!(err.contains("\"nope\": not a job"), "{err}");
}

/// Of an output, only the runs that gave it, though its recipe gave others; and a copy to
/// another store is no run of the job.
#[test]
fn an_outputs_runs_are_those_that_gave_it() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    fs::create_dir(&dir).unwrap();
    project(
        &dir,
        &[
            (
                "rand",
                "r1",
                "busybox head -c 8 /dev/urandom | busybox od -x > f",
            ),
            ("j", "r1", "echo > f"),
        ],
    );
    run(&dir, true, &["build"]);
    let (json, _) = run(&dir, true, &["job", "show", "rand", "--json"]);
    let at = json
        .find("\"oh\": \"oh_")
        .unwrap_or_else(|| panic!("{json}"));
    let oh = json[at..].split('"').nth(3).unwrap().to_owned();
    run(&dir, false, &["check", "rand"]);
    let (_, err) = run(&dir, true, &["job", "log", "rand", "--list"]);
    assert_eq!(listed(&err).len(), 2, "{err}");
    let (_, err) = run(&dir, true, &["job", "log", &oh, "--list"]);
    assert_eq!(listed(&err), ["run 1/1, ok, job rand"], "{err}");

    // Placed in another store now: its result is copied there.
    let lab = tmp.path().join("lab");
    run(&dir, true, &["store", "init", lab.to_str().unwrap()]);
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let placed = graph
        .replacen(
            "\"xin\": 1,",
            "\"xin\": 1, \"stores\": [{\"name\": \"lab\", \"path\": \"../lab\"}],",
            1,
        )
        .replacen(
            "\"script\": \"echo > f\"}",
            "\"script\": \"echo > f\"}, \"meta\": {\"store\": \"lab\"}",
            1,
        );
    fs::write(dir.join("xin.json"), placed).unwrap();
    run(&dir, true, &["store", "locations", "makeitso"]);
    let (_, err) = run(&dir, true, &["job", "log", "j", "--list"]);
    assert_eq!(listed(&err)[0], "run 1/2, ok, job j", "{err}");
    assert!(
        listed(&err)[1].starts_with("run 2/2, copied to lab (ok"),
        "{err}"
    );
}

/// What never ran has no log: why, and what it is.
#[test]
fn what_never_ran_says_so() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("data"), "data").unwrap();
    let write = |script: &str| {
        project(dir, &[("j", "r1", script)]);
        let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
        let head = graph.strip_suffix("}}").unwrap();
        let url = format!("file://{}/data", dir.display());
        let dl = format!(r#", "dl": {{"kind": "fetch", "drv": {{"url": "{url}"}}}}}}}}"#);
        fs::write(dir.join("xin.json"), format!("{head}{dl}")).unwrap();
    };
    write("cat $in_r > f");
    run(dir, true, &["build"]);
    let (_, err) = run(dir, true, &["job", "log", "r1"]);
    let year = |l: &str| l.split(" started ").nth(1).map(|t| t[..4].to_owned());
    let when = err
        .lines()
        .find_map(year)
        .unwrap_or_else(|| panic!("{err}"));
    assert!(
        when.parse::<i32>().unwrap() > 2000 && err.contains("  ingested  by the build started"),
        "{err}"
    );
    // The lock: written by the first build, there before the second.
    let lock = |when: &str| {
        let (show, _) = run(dir, true, &["snapshot", "show"]);
        let line = show.lines().find(|l| l.starts_with("  lock ")).unwrap();
        let oh = line.split_whitespace().nth(1).unwrap();
        let (_, err) = run(dir, true, &["job", "log", oh]);
        let is = format!("xin.lock {when} the build of snapshot ");
        assert!(err.contains(&is), "{err}");
    };
    lock("after");
    run(dir, true, &["build"]);
    lock("before");

    fs::remove_file(dir.join("r1")).unwrap();
    run(dir, false, &["build"]);
    let (_, err) = run(dir, false, &["job", "log", "r1"]);
    assert!(
        err.contains("r1 has no log: it failed before xin ran anything for it (snapshot ")
            && err.contains(". The error:\n    "),
        "{err}"
    );
}
