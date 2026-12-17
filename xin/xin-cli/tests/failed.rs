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
    project(
        dir,
        &[
            ("short", "r1", "cat nope"),
            ("long", "r1", "seq 1 30 >&2; exit 1"),
        ],
    );
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    // All of a short stderr, under its own heading; an empty stdout says so.
    let short = &out[out.find("FAILED    short").expect(&out)..];
    assert!(
        short.contains(
            "stderr: all 1 line(s)\n          │ cat: can't open 'nope': No such file or directory\n          stdout: (empty)\n"
        ),
        "{out}"
    );
    // The end of a long one, saying it is the end and how to see all of it.
    let long = &out[out.find("FAILED    long").expect(&out)..];
    assert!(
        long.contains(
            "stderr: last 10 of 30 lines; all: \"xin job log 'long' --stderr\"\n          │ 21\n"
        ),
        "{out}"
    );
    assert!(long.contains("│ 30\n") && !long.contains("│ 20\n"), "{out}");
    // A job id that is almost one: the commands name the ones it may have meant.
    for cmd in [
        &["job", "show", "shrt"][..],
        &["job", "log", "shrt"],
        &["job", "enter", "shrt"],
        &["check", "diff", "shrt"],
    ] {
        let o = xin(dir, cmd);
        assert!(
            !o.status.success() && text(&o).contains("\n  did you mean: short?"),
            "{cmd:?}: {}",
            text(&o)
        );
    }
    let o = xin(dir, &["job", "history", "shrt"]);
    assert!(
        text(&o).contains("\n  did you mean: short?"),
        "{}",
        text(&o)
    );
    // Each command on a line of its own, under the job id.
    assert!(
        long.contains("\n          script: \"xin job show 'long'\"\n          inspect: \"xin job enter 'long'\"\n"),
        "{out}"
    );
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
    assert_eq!(
        now.lines().filter(|l| l.starts_with("run ")).count(),
        1,
        "{now}"
    );
    // With it: both versions' runs, oldest first, and the log of the literal last one.
    let o = xin(dir, &["job", "log", "j", "--history", "--list"]);
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(
        err.starts_with("j: 2 version(s) over the history\n"),
        "{err}"
    );
    let runs: Vec<&str> = err.lines().filter(|l| l.starts_with("run ")).collect();
    assert!(
        runs.len() == 2 && runs[0].starts_with("run 1/2") && runs[1].contains("exit (1)"),
        "{err}"
    );
    // One stream alone: just that log, no run list.
    let o = xin(dir, &["job", "log", "j", "--history", "--stdout"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "second\n");
    assert_eq!(String::from_utf8_lossy(&o.stderr), "");
    // It takes a job id.
    let o = xin(dir, &["job", "log", "j:out", "--history"]);
    assert!(
        !o.status.success() && text(&o).contains("--history takes a job id"),
        "{}",
        text(&o)
    );
}

#[test]
fn the_log_of_one_run_and_what_it_used() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[("j", "r1", "echo first >&2; cat $in_r > f")]);
    assert!(xin(dir, &["build"]).status.success());
    project(dir, &[("j", "r1", "echo second >&2; exit 1")]);
    assert!(!xin(dir, &["build"]).status.success());

    // The run list says what each run used.
    let o = xin(dir, &["job", "log", "j", "--history", "--list"]);
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    let runs: Vec<&str> = err.lines().filter(|l| l.starts_with("run ")).collect();
    assert!(
        runs.len() == 2
            && runs
                .iter()
                .all(|r| r.contains("  cpu ") && r.contains("  peak ")),
        "{err}"
    );
    // Any run's stderr, by its number in that list, after what it used.
    let o = xin(
        dir,
        &["job", "log", "j", "--history", "--run", "1", "--stderr"],
    );
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "first\n",
        "{}",
        text(&o)
    );
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("run 1/2 used cpu "),
        "{}",
        text(&o)
    );
    let o = xin(
        dir,
        &["job", "log", "j", "--history", "--run", "2", "--stderr"],
    );
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "second\n",
        "{}",
        text(&o)
    );
    let o = xin(dir, &["job", "log", "j", "--history", "--run", "3"]);
    assert!(
        !o.status.success() && text(&o).contains("there is no run 3: j has 2 run(s)"),
        "{}",
        text(&o)
    );
    // `xin job show` too.
    let o = xin(dir, &["job", "show", "j"]);
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("\nused     cpu "),
        "{}",
        text(&o)
    );
}

#[test]
fn a_path_into_the_store_names_its_job() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[("j", "r1", "echo made; cat $in_r > f")]);
    // A view other than xin-results/: an export's.
    let graph = fs_err::read_to_string(dir.join("xin.json")).unwrap();
    let graph = graph.replacen(
        "{\"xin\": 1,",
        "{\"xin\": 1, \"exports\": {\"mine\": {\"j\": [\"out\"]}},",
        1,
    );
    fs_err::write(dir.join("xin.json"), graph).unwrap();
    let o = xin(dir, &["build", "mine"]);
    assert!(o.status.success(), "{}", text(&o));
    let link = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|n| n.starts_with("xin-results-"));
    let view = link.unwrap_or_else(|| panic!("no export view: {}", text(&o)));
    // The link itself, and a path inside the object it points to.
    for path in [format!("{view}/j"), format!("{view}/j/f")] {
        let o = xin(dir, &["job", "log", &path, "--stdout"]);
        assert_eq!(
            String::from_utf8_lossy(&o.stdout),
            "made\n",
            "{path}: {}",
            text(&o)
        );
        let o = xin(dir, &["job", "history", &path]);
        let out = text(&o);
        assert!(
            o.status.success()
                && out.contains(&format!("{path}: output out of job j"))
                && out.contains("built"),
            "{path}: {out}"
        );
    }
}
