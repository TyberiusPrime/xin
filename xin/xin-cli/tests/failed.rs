//! A failed job, through the `xin` binary: what `xin build` says about it, its logs, and
//! deleting what failed runs left.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{XIN, project, text, xin};
use fs_err as fs;

/// D-201: a recipe with several ids runs once, and has one line, also when it fails.
#[test]
fn one_recipe_under_several_ids_has_one_line() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let good = "sleep 0.3; echo x > x";
    project(
        dir,
        &[
            ("a/good", "r1", good),
            ("b/good", "r1", good),
            ("c/good", "r1", good),
            ("a/bad", "r1", "cat nope"),
            ("b/bad", "r1", "cat nope"),
        ],
    );
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    let lines = |what: &str| -> Vec<&str> { out.lines().filter(|l| l.contains(what)).collect() };
    let good = lines("/good  ");
    assert!(
        good.len() == 1 && good[0].starts_with("built") && good[0].ends_with("  (3 ids)"),
        "{out}"
    );
    let bad = lines("/bad (ih_");
    assert!(
        bad.len() == 1 && bad[0].starts_with("FAILED") && bad[0].ends_with("  (2 ids)"),
        "{out}"
    );
    assert!(dir.join("results-partial/c/good/x").exists());
}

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
    // The end of a long one, saying it is the end and how to see all of it. The run is named
    // by its ih, after the job id and in each command (D-153).
    let long = &out[out.find("FAILED    long (ih_").expect(&out)..];
    let ih = &long["FAILED    long (".len()..][..15];
    assert!(
        long.contains(&format!(
            "stderr: last 10 of 30 lines; all: \"xin job log {ih} --stderr\"\n          │ 21\n"
        )),
        "{out}"
    );
    let o = xin(dir, &["job", "log", ih, "--stderr"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout).lines().count(),
        30,
        "{}",
        text(&o)
    );
    let o = xin(dir, &["job", "show", ih]);
    assert!(
        o.status.success() && text(&o).contains("job      long\n"),
        "{}",
        text(&o)
    );
    assert!(long.contains("│ 30\n") && !long.contains("│ 20\n"), "{out}");
    // A job id that is almost one: the commands name the ones it may have meant.
    for cmd in [
        &["job", "show", "shrt"][..],
        &["job", "log", "shrt"],
        &["job", "enter", "shrt"],
        &["job", "diff", "shrt", "--conflict"],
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
        long.contains(&format!(
            "\n          script: \"xin job show {ih}\"\n          inspect: \"xin job enter {ih}\"\n"
        )),
        "{out}"
    );
}

/// `timeout=` (D-177): the job and what it started are killed, the message says after how long;
/// raising it doesn't rebuild what is built. The old name is an error.
#[test]
fn a_job_over_its_timeout_fails() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]); // for `base/`
    fs_err::remove_file(dir.join("xin.json")).unwrap();
    let build = |option: &str| {
        let program = format!(
            "import xin\nsh = xin.with_base(xin.ingest(\"base\"))\n\
             sh.build(\"quick\", script=t\"echo a > a\", {option})\n\
             sh.build(\"slow\", script=t\"sleep 100 & sleep 100\", {option})\n"
        );
        fs_err::write(dir.join("xinfile.py"), program).unwrap();
        let o = xin(dir, &["build"]);
        assert!(!o.status.success(), "{}", text(&o));
        text(&o)
    };
    let start = Instant::now();
    let out = build("timeout=1");
    assert!(out.contains("timed out after 1s (raise timeout=)"), "{out}");
    assert!(start.elapsed() < Duration::from_secs(60), "{out}");
    let ran = |out: &str| {
        out.lines()
            .any(|l| l.starts_with("built") && l.contains("quick"))
    };
    assert!(ran(&out), "{out}");
    let out = build("timeout=\"2s\"");
    assert!(out.contains("timed out after 2s"), "{out}");
    assert!(!ran(&out), "{out}");
    let out = build("walltime=1");
    assert!(
        out.contains("unexpected keyword argument 'walltime'"),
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

    // The list has every version's runs, oldest first, and --run and --all go by it (D-184).
    let o = xin(dir, &["job", "log", "j", "--list"]);
    let list = String::from_utf8_lossy(&o.stderr).to_string();
    let runs: Vec<&str> = list.lines().filter(|l| l.starts_with("run ")).collect();
    assert!(
        runs.len() == 2 && runs[0].starts_with("run 1/2") && runs[1].contains("exit (1)"),
        "{list}"
    );
    let o = xin(dir, &["job", "log", "j", "--run", "2", "--stdout"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "second\n");
    let o = xin(dir, &["job", "log", "j", "--all", "--stdout"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "first\nsecond\n");
    // One version's: by snapshot.
    let o = xin(dir, &["job", "log", "j", "--list", "--snap", "HEAD"]);
    assert_eq!(text(&o).matches("run ").count(), 1, "{}", text(&o));
    // The plain log is the current version's, without numbers, as they would not be --run's.
    let o = xin(dir, &["job", "log", "j"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "first\n");
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(
        err.starts_with("run  ") && err.contains("── stdout of the latest run ──"),
        "{err}"
    );
    // With --history: the log of the literal last one.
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
fn log_headers_start_a_line() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // Neither log ends in a newline.
    project(
        dir,
        &[("j", "r1", "echo -n out; echo -n err >&2; cat $in_r > f")],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    // Both streams into one file, as in `xin job log j > file 2>&1`.
    let path = dir.join("both");
    let file = fs_err::File::create(&path).unwrap().into_parts().0;
    let status = Command::new(XIN)
        .args(["job", "log", "j"])
        .current_dir(dir)
        .stdout(file.try_clone().unwrap())
        .stderr(file)
        .status()
        .unwrap();
    assert!(status.success());
    let both = fs_err::read_to_string(&path).unwrap();
    assert!(
        both.ends_with(
            "\n── stdout of the latest run ──\nout\n── stderr of the latest run ──\nerr"
        ),
        "{both}"
    );
    // The added newline is not in the log itself.
    let o = xin(dir, &["job", "log", "j"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "outerr");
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
    // A view other than results/: an export's.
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
        .find(|n| n.starts_with("results-"));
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

/// D-148: plain `xin store gc` leaves failed attempts alone; `xin failed gc` and `xin store gc
/// --failed` only say what they would delete unless given `--yes`. And `xin store sweep`, `xin
/// store rm`: a dry run unless told otherwise.
#[test]
fn deleting_failed_attempts_needs_yes() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[("j", "r1", "echo oops >&2; exit 1")]);
    assert!(!xin(dir, &["build"]).status.success());
    let attempts = || {
        let o = xin(dir, &["failed", "list"]);
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| l.starts_with("failed/"))
            .count()
    };
    assert_eq!(attempts(), 1);

    let o = xin(dir, &["store", "gc"]);
    let out = text(&o);
    assert!(o.status.success() && !out.contains("failed"), "{out}");
    assert!(!out.contains("dry run"), "{out}");
    assert_eq!(attempts(), 1, "plain gc keeps failed attempts");

    for cmd in [&["failed", "gc"][..], &["store", "gc", "--failed"]] {
        let o = xin(dir, cmd);
        let out = text(&o);
        assert!(o.status.success(), "{cmd:?}: {out}");
        assert!(
            out.contains("failed:    1 attempt(s) would be removed")
                && out.contains("dry run: nothing was deleted; add --yes to do it"),
            "{cmd:?}: {out}"
        );
        assert_eq!(attempts(), 1, "{cmd:?}");
    }
    // An explicit dry run needs no hint, even with --yes.
    let o = xin(dir, &["failed", "gc", "-n", "--yes"]);
    let out = text(&o);
    assert!(
        out.contains("would be removed") && !out.contains("dry run"),
        "{out}"
    );
    let o = xin(dir, &["failed", "gc", "--keep", "1"]);
    assert!(!o.status.success(), "--keep is gone: {}", text(&o));
    let o = xin(dir, &["store", "gc", "--failed", "--yes"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("failed:    1 attempt(s) removed"),
        "{out}"
    );
    assert_eq!(attempts(), 0);

    // The window's options need --trim or --prune; --keep-pins needs --prune.
    for cmd in [
        &["store", "gc", "--days", "3"][..],
        &["store", "gc", "--before", "2026-01-01"],
        &["store", "gc", "--trim", "--keep-pins"],
        &[
            "store",
            "gc",
            "--trim",
            "--days",
            "3",
            "--before",
            "2026-01-01",
        ],
    ] {
        let o = xin(dir, cmd);
        assert!(!o.status.success(), "{cmd:?}: {}", text(&o));
    }

    let o = xin(dir, &["store", "sweep", "-n"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("would sweep 0 trash entries"),
        "{out}"
    );

    let store = dir.join(".xin/store");
    let o = xin(dir, &["store", "rm"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("would remove store") && out.contains("add --yes to do it"),
        "{out}"
    );
    assert!(store.exists());
    let o = xin(dir, &["store", "rm", "--yes"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!store.exists());
}

/// D-158: while a build runs, `xin job show` of a job that build has says what it shows is an
/// earlier build's entry when that may not be what runs: one that failed there, or that is
/// another job now. A job the earlier build left as it is now shows without a word; one in
/// no finished build is said to be in the running one.
#[test]
fn a_running_build_is_named_when_an_older_entry_is_shown() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("fine", "r1", "echo ok > out"),
            ("same", "fine", "echo same > out"),
            ("dep", "r1", "echo 1 > out"),
            ("use", "dep", "echo use > out"),
            ("slow", "r1", "exit 1"),
        ],
    );
    assert!(!xin(dir, &["build"]).status.success());
    project(
        dir,
        &[
            ("fine", "r1", "echo ok > out"),
            ("same", "fine", "echo same > out"),
            ("dep", "r1", "echo 2 > out"),
            ("use", "dep", "echo use > out"),
            ("slow", "r1", "sleep 60"),
            ("fresh", "r2", "sleep 60"),
        ],
    );
    let mut build = std::process::Command::new(common::XIN)
        .args(["--no-status", "build"])
        .current_dir(dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let slow = loop {
        let o = xin(dir, &["job", "show", "slow"]);
        if text(&o).contains("no result yet") || std::time::Instant::now() > end {
            break o;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let fine = xin(dir, &["job", "show", "fine"]);
    let fresh = xin(dir, &["job", "show", "fresh"]);
    // Their own recipes are as before; what `use` is made from isn't.
    let same = xin(dir, &["job", "show", "same"]);
    let used = xin(dir, &["job", "show", "use"]);
    // A clean stop (D-107): xin cancels its jobs, which a kill would leave sleeping.
    // SAFETY: a signal to our own child, which `wait` below reaps.
    unsafe { libc::kill(build.id() as libc::pid_t, libc::SIGTERM) };
    let _ = build.wait();
    let out = text(&slow);
    assert!(slow.status.success(), "{out}");
    assert!(
        out.contains(
            "has slow but no result yet (still running, or killed); shown is slow as build "
        ) && out.contains("left it (failed): what it runs and reads may have changed since"),
        "{out}"
    );
    assert!(
        fine.status.success() && !text(&fine).contains("no result yet"),
        "{}",
        text(&fine)
    );
    assert!(!text(&same).contains("no result yet"), "{}", text(&same));
    assert!(
        text(&used).contains("has use but no result yet"),
        "{}",
        text(&used)
    );
    assert!(
        text(&fresh).contains("fresh: in no finished build yet; build ")
            && text(&fresh).contains(" has it but no result yet (still running, or killed)"),
        "{}",
        text(&fresh)
    );
}

/// `xin snapshot failed` (D-170): the failed jobs of a finished build, and of one still running
/// (from its journal).
#[test]
fn the_failed_jobs_of_a_build_finished_or_running() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("ok", "r1", "cat $in_r > f"),
            ("bad", "r1", "echo oops >&2; exit 3"),
            ("after", "bad", "cat $in_r > f"),
        ],
    );
    assert!(!xin(dir, &["build"]).status.success());
    // Piped: each failed job's FAILED block on stdout, as the build printed it (D-174); the
    // header on stderr.
    let o = xin(dir, &["snapshot", "failed"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    let heads: Vec<&str> = out.lines().filter(|l| l.starts_with("FAILED")).collect();
    assert!(
        heads.len() == 1 && heads[0].starts_with("FAILED    bad (ih_"),
        "{}",
        text(&o)
    );
    assert!(
        out.contains("          exit code 3\n")
            && out.contains("          │ oops\n")
            && out.contains("          script: \"xin job show ih_"),
        "{out}"
    );
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(
        err.contains("[HEAD]: finished, 1 of ") && err.contains("(1 skipped)"),
        "{err}"
    );
    // Its ih finds the run.
    let ih = heads[0]
        .split(['(', ')'])
        .nth(1)
        .expect("FAILED <job> (<ih>)");
    let o = xin(dir, &["job", "log", ih, "--stderr"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "oops\n", "{}", text(&o));
    let o = xin(dir, &["snapshot", "errors", "HEAD", "--json"]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        out.contains("\"finished\": true")
            && out.contains("\"bad\": {")
            && !out.contains("\"after\": {"),
        "{out}"
    );

    // A build still running: what failed so far, from its journal.
    project(
        dir,
        &[
            ("slow", "r1", "sleep 30; cat $in_r > f"),
            ("worse", "r2", "echo oops >&2; exit 4"),
        ],
    );
    let mut child = Command::new(XIN)
        .args(["--no-status", "build"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let seen = loop {
        let o = xin(dir, &["snapshot", "failed"]);
        let t = text(&o);
        if t.contains("FAILED    worse (ih_") {
            break t;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "{t}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        seen.contains("no result yet (still running, or xin was killed): 1 failed of the "),
        "{seen}"
    );
    assert!(child.try_wait().unwrap().is_none(), "the build ended early");
    child.kill().unwrap();
    child.wait().unwrap();
    // Killed: the journal still says what it did.
    let o = xin(dir, &["snapshot", "failed", "--json"]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        out.contains("\"finished\": false") && out.contains("\"worse\": {"),
        "{out}"
    );
}

/// `xin snapshot times` (D-183): when each job ran and how long it took; a cached job's is the
/// run that made it, and a build still running has those settled so far.
#[test]
fn the_times_of_a_builds_jobs() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // The table's rows: job id → its cells.
    let times = |args: &[&str]| -> (Vec<Vec<String>>, String) {
        let o = xin(dir, &[&["snapshot", "times"], args].concat());
        assert!(o.status.success(), "{}", text(&o));
        let rows = String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(|l| l.split('\t').map(str::to_owned).collect())
            .collect();
        (rows, String::from_utf8_lossy(&o.stderr).into_owned())
    };
    let row = |rows: &[Vec<String>], id: &str| -> Vec<String> {
        rows.iter()
            .find(|r| r[3] == id)
            .unwrap_or_else(|| panic!("no {id}: {rows:?}"))
            .clone()
    };
    let slow = ("slow", "r1", "sleep 1; cat $in_r > f");
    project(
        dir,
        &[
            slow,
            ("next", "slow", "cat $in_r/f > f"),
            ("bad", "next", "exit 3"),
            ("after", "bad", "cat $in_r > f"),
        ],
    );
    assert!(!xin(dir, &["build"]).status.success());
    let (first, err) = times(&[]);
    assert_eq!(first[0], ["STARTED (UTC)", "TOOK", "STATE", "JOB", "IH"]);
    let ids: Vec<&str> = first[1..].iter().map(|r| r[3].as_str()).collect();
    assert_eq!(ids, ["after", "slow", "next", "bad"], "{first:?}");
    let r = row(&first, "slow");
    assert!(
        r[1].parse::<f64>().unwrap() >= 1.0 && r[2] == "built",
        "{r:?}"
    );
    let r = row(&first, "after");
    assert!(
        r[0].is_empty() && r[1].is_empty() && r[2] == "skipped",
        "{r:?}"
    );
    assert_eq!(row(&first, "bad")[2], "failed");
    assert!(
        err.contains("[HEAD]: finished in ") && err.contains(": 3 job(s) ran, "),
        "{err}"
    );
    let (by, _) = times(&["--sort", "took"]);
    assert_eq!(by.last().unwrap()[3], "slow", "{by:?}");

    // Cached: the run that made it, also in a build that is still running.
    project(dir, &[slow, ("long", "slow", "sleep 30; cat $in_r/f > f")]);
    let mut child = Command::new(XIN)
        .args(["--no-status", "build"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let (rows, err) = loop {
        let (rows, err) = times(&[]);
        if err.contains("no result yet") && rows.iter().any(|r| r[3] == "slow") {
            break (rows, err);
        }
        assert!(start.elapsed() < Duration::from_secs(20), "{rows:?} {err}");
        std::thread::sleep(Duration::from_millis(100));
    };
    child.kill().unwrap();
    child.wait().unwrap();
    let (now, then) = (row(&rows, "slow"), row(&first, "slow"));
    assert_eq!(now[2], "cached");
    assert_eq!(now[..2], then[..2]);
    assert!(err.contains(": 0 job(s) ran"), "{err}");
    // The job's history has the wall time too.
    let o = xin(dir, &["job", "history", "slow"]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    let lines: Vec<Vec<&str>> = out.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(lines[0][3..5], ["STATE", "TOOK"], "{out}");
    assert_eq!(lines[1][3..5], ["built", then[1].as_str()], "{out}");
    let o = xin(dir, &["snapshot", "times", "HEAD~1", "--json"]);
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    assert!(
        out.contains("\"finished\": true")
            && out.contains("\"slow\": {")
            && out.contains("\"wall_ms\": "),
        "{out}"
    );
}

/// Commands that only show something write nothing to the store (D-189): no lease, and the trash
/// stays for the next command that writes.
#[test]
fn commands_that_show_leave_no_trace() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[("good", "r1", "echo hi > $out/x"), ("bad", "r1", "exit 1")],
    );
    let o = xin(dir, &["build"]);
    assert!(!o.status.success(), "{}", text(&o));
    let store = dir.join(".xin/store");
    let shard = fs::read_dir(store.join("o")).unwrap().next().unwrap();
    let trash = shard.unwrap().path().join(".trash-x");
    fs::create_dir(&trash).unwrap();
    // Making and removing a lease changes these directories' times.
    let times =
        || ["roots/tmp", "tmp"].map(|d| fs::metadata(store.join(d)).unwrap().modified().unwrap());
    let before = times();
    let shows: &[&[&str]] = &[
        &["job", "show", "good"],
        &["job", "show", "good", "--json"],
        &["job", "log", "good"],
        &["job", "history", "good"],
        &["job", "diff", "good"],
        &["job", "accessed", "good"],
        &["snapshot", "list"],
        &["snapshot", "show"],
        &["snapshot", "failed"],
        &["snapshot", "times"],
        &["snapshot", "diff", "HEAD"],
        &["snapshot", "bookmark"],
        &["check", "report"],
        &["failed", "list"],
        &["store", "list"],
        &["store", "roots"],
        &["store", "locations", "verify"],
    ];
    for args in shows {
        // Some have nothing to show here (no traced run, one version): that is no matter.
        let out = text(&xin(dir, args));
        assert!(!out.contains("not writable"), "{args:?}: {out}");
        assert!(trash.exists(), "{args:?} swept the trash: {out}");
        assert_eq!(times(), before, "{args:?} took a lease: {out}");
    }
    let o = xin(dir, &["job", "show", "good"]);
    assert!(
        o.status.success() && text(&o).contains("job      good\n"),
        "{}",
        text(&o)
    );
    // One that writes sweeps it.
    let o = xin(dir, &["snapshot", "bookmark", "b"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!trash.exists());
}

#[test]
fn an_empty_log_says_so() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[("j", "r1", "echo oops >&2; exit 1")]);
    assert!(!xin(dir, &["build"]).status.success());
    let o = xin(dir, &["job", "log", "j"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "oops\n");
    let err = String::from_utf8_lossy(&o.stderr).to_string();
    assert!(
        err.contains("── stdout of the latest run (empty) ──\n")
            && err.contains("── stderr of the latest run ──\n"),
        "{err}"
    );
}

/// A progress bar redraws one line with carriage returns: the block shows what it left, however
/// long the whole line is.
#[test]
fn a_failed_job_shows_what_a_progress_bar_left() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let zeros = "head -c 100000 /dev/zero | busybox tr '\\\\0'";
    let bar = format!("{zeros} '\\\\r' >&2; busybox printf 'at 73%%' >&2; exit 1");
    let one = format!("{zeros} x >&2; busybox printf 'the end' >&2; exit 1");
    project(
        dir,
        &[
            ("bar", "r1", &bar),
            ("one", "r1", &one),
            (
                "returns",
                "r1",
                "busybox printf '10%%\\\\r50%%\\\\r' >&2; exit 1",
            ),
        ],
    );
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    let block = |job: &str| {
        let b = &out[out.find(&format!("FAILED    {job} (ih_")).expect(&out)..];
        b[..b.find("script").expect(&out)].to_owned()
    };
    // More than the end of a log that is looked at, and all of it one line.
    assert!(block("bar").contains("│ at 73%\n"), "{}", block("bar"));
    // Cut at its start, as its end is what says what went wrong.
    let b = block("one");
    assert!(b.contains("│ …x") && b.contains("xthe end\n"), "{b}");
    assert!(b.len() < 1000, "{b}");
    // The cursor is back at the start of the line, which still shows.
    let b = block("returns");
    assert!(b.contains("│ 50%\n"), "{b}");
}

/// Of a log with long lines the block may have fewer than its ten: whole ones, not the one
/// that the end it looks at starts in.
#[test]
fn a_failed_job_shows_whole_lines_of_a_long_log() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let line = "head -c 20000 /dev/zero | busybox tr '\\\\0' x";
    let script = format!("for i in $(seq 1 6); do echo -n line $i; {line}; echo; done >&2; exit 1");
    project(dir, &[("j", "r1", &script)]);
    let out = text(&xin(dir, &["build"]));
    assert!(out.contains("stderr: last 3 of 6 lines; all: "), "{out}");
    let shown: Vec<&str> = out.lines().filter(|l| l.contains("│ ")).collect();
    assert_eq!(shown.len(), 3, "{out}");
    for (l, n) in shown.iter().zip(4..) {
        assert!(
            l.contains(&format!("│ line {n}xxx")) && l.ends_with("x…"),
            "{l}"
        );
    }
}

/// `xin job log` takes a job by its hash, an output's hash, or a piece of either; a path that
/// a `--history` can't take is an error, and a hash that matches nothing isn't a job.
#[test]
fn the_log_by_hash() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[("j", "r1", "echo made; cat $in_r > f")]);
    assert!(xin(dir, &["build"]).status.success());
    let o = xin(dir, &["job", "show", "--json", "j"]);
    let json = String::from_utf8_lossy(&o.stdout).into_owned();
    let hash = |kind: &str| {
        // The job's own outputs, not its inputs.
        let from = json.find("\"outputs\"").filter(|_| kind == "oh_");
        let json = &json[from.unwrap_or(0)..];
        let at = json.find(kind).unwrap_or_else(|| panic!("{json}"));
        json[at..].split('"').next().unwrap().to_owned()
    };
    let (ih, oh) = (hash("ih_"), hash("oh_"));
    // `ih_` with 4 characters is the shortest; bare hex and capitals do too.
    for what in [
        &ih[..],
        &ih[..7],
        &oh[..15],
        &ih[3..15],
        &ih[3..].to_uppercase(),
    ] {
        let o = xin(dir, &["job", "log", what, "--stdout"]);
        assert_eq!(
            String::from_utf8_lossy(&o.stdout),
            "made\n",
            "{what}: {}",
            text(&o)
        );
    }
    let o = xin(dir, &["job", "log", &ih[..6]]);
    assert!(
        !o.status.success() && text(&o).contains("not a hash prefix (≥ 4 hex characters)"),
        "{}",
        text(&o)
    );

    // `xin job history`: a hash that nothing matches is an error of its own; bare hex is then
    // taken as a job id.
    for (what, says) in [
        ("ih_000000000000", "nothing in the store matches"),
        ("oh_000000000000", "nothing in the store matches"),
        ("000000000000", "not in the last 1 snapshot(s)"),
    ] {
        let o = xin(dir, &["job", "history", what]);
        let out = text(&o);
        assert!(out.contains(says), "{what}: {out}");
        assert_eq!(
            out.contains("nothing in the store matches"),
            what.contains('_'),
            "{out}"
        );
    }
    let o = xin(dir, &["job", "log", "j:out", "--history"]);
    assert!(
        !o.status.success() && text(&o).contains("--history takes a job id, not an output: j"),
        "{}",
        text(&o)
    );
}

/// A log longer than the 64 kB its end is looked for in, and one exactly that long: the number
/// of lines is that of the whole log, and no line shown is a cut one.
#[test]
fn a_log_as_long_as_the_window() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // 65536 bytes in two lines: 20 of `a`, the rest of `b`.
    for (extra, more) in [(0, false), (1, true)] {
        let script = format!(
            "echo aaaaaaaaaaaaaaaaaaa >&2; head -c {} /dev/zero | tr '\\\\0' b >&2; echo >&2; exit 1",
            65536 - 20 - 1 + extra
        );
        project(dir, &[("j", "r1", &script)]);
        let bin = dir.join("base/bin");
        let _ = fs_err::os::unix::fs::symlink("busybox", bin.join("tr"));
        fs_err::create_dir_all(dir.join("base/dev")).unwrap();
        let out = text(&xin(dir, &["build"]));
        assert_eq!(out.contains("│ aaaaaaaaaaaaaaaaaaa"), !more, "{out}");
        assert!(out.contains("bbbbbbbb"), "{out}");
    }
}

/// `xin job show` of what isn't a built job: leaves say where their content came from, a
/// failed job why and where its attempt is; and what has no script or nothing to enter.
#[test]
fn job_show_of_leaves_and_failures() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("bad", "r1", "echo > part; exit 3"),
            ("after", "bad", "echo > f"),
        ],
    );
    let up = dir.join("up.txt");
    fs_err::write(&up, "x").unwrap();
    let graph = fs_err::read_to_string(dir.join("xin.json")).unwrap();
    let head = graph.strip_suffix("}}").unwrap();
    let write = |url: &std::path::Path| {
        let graph = format!(
            r#"{head},
"dl": {{"kind": "fetch", "drv": {{"url": "file://{}"}}}},
"salty": {{"kind": "build", "drv": {{"base": "base", "script": "echo > f", "salt": "2"}}}}}},
"exports": {{"default": {{"bad": ["out"], "after": ["out"], "salty": ["out"], "dl": ["out"]}}, "other": {{"dl": ["out"]}}}}}}"#,
            url.display()
        );
        fs_err::write(dir.join("xin.json"), graph).unwrap();
    };
    write(&up);
    assert!(!xin(dir, &["build"]).status.success());
    let show = |args: &[&str]| {
        let o = xin(dir, &[&["job", "show"], args].concat());
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        out
    };
    let line = |out: &str, head: &str| {
        let l = out.lines().find(|l| l.starts_with(&format!("{head:<9}")));
        l.map(|l| l[9..].to_owned())
    };

    // An ingest: no ih, no run, not exported; its source.
    let out = show(&["r1"]);
    assert_eq!(
        line(&out, "from").as_deref(),
        Some(dir.join("r1").to_str().unwrap())
    );
    for head in ["ih", "recipe", "exports", "ran", "nix", "store"] {
        assert_eq!(line(&out, head), None, "{out}");
    }
    let json = show(&["r1", "--json"]);
    assert!(
        !json.contains("\"why\"") && !json.contains("\"nix_path\""),
        "{json}"
    );
    // A fetch: its URL.
    let out = show(&["dl"]);
    assert_eq!(
        line(&out, "from"),
        Some(format!("file://{}", up.display())),
        "{out}"
    );
    assert_eq!(line(&out, "exports").as_deref(), Some("default, other"));
    assert!(
        line(&out, "ran").unwrap().ends_with("ok  (run 1 of 1)"),
        "{out}"
    );
    assert!(
        line(&out, "recipe").unwrap().contains(".xin/store/d/"),
        "{out}"
    );

    // A salt shows, when there is one.
    assert_eq!(line(&show(&["salty"]), "salt").as_deref(), Some("2"));
    assert!(show(&["salty", "--json"]).contains("\"salt\": \"2\""));

    // A failed job: why, no output, its attempt; and once that is deleted, that.
    let out = show(&["bad"]);
    assert!(
        line(&out, "state")
            .unwrap()
            .starts_with("failed: exit code 3  ("),
        "{out}"
    );
    assert_eq!(line(&out, "outputs").as_deref(), Some("out  -"));
    assert_eq!(line(&out, "salt"), None);
    let kept = line(&out, "failed").unwrap();
    assert!(
        kept.starts_with(".xin/store/failed/") && kept.ends_with('/'),
        "{out}"
    );
    assert!(dir.join(&kept).is_dir(), "{kept}");
    let json = show(&["bad", "--json"]);
    assert!(
        json.contains("\"why\": \"exit code 3\"")
            && json.contains("\"exists\": true")
            && !json.contains("\"salt\""),
        "{json}"
    );
    let o = xin(dir, &["failed", "gc", "--yes"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = show(&["bad"]);
    assert!(
        line(&out, "failed").unwrap().ends_with(": deleted"),
        "{out}"
    );
    assert!(show(&["bad", "--json"]).contains("\"exists\": false"));

    // Nothing to enter: its attempt is gone, or it never ran.
    let o = xin(dir, &["job", "enter", "bad"]);
    assert!(
        !o.status.success()
            && text(&o).contains("bad: failed without outputs and without a kept attempt"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["job", "show", "after"]);
    assert!(
        !o.status.success()
            && text(&o).contains("after: no recipe in its snapshot entry (state skipped)"),
        "{}",
        text(&o)
    );
}

/// A fetch has a recipe, but no script and no sandbox to enter: `xin job show --script` and
/// `xin job enter` say so, whether it succeeded or failed. `xin job show` shows a failed leaf,
/// with why it failed.
#[test]
fn leaves_have_no_script_also_failed_ones() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let up = dir.join("up.txt");
    fs_err::write(&up, "x").unwrap();
    for (file, state) in [("up.txt", "fetched"), ("gone.txt", "failed")] {
        let url = format!("file://{}", dir.join(file).display());
        fs_err::write(
            dir.join("xin.json"),
            format!(
                r#"{{"xin": 1, "nodes": {{"dl": {{"kind": "fetch", "drv": {{"url": "{url}"}}}}}}}}"#
            ),
        )
        .unwrap();
        xin(dir, &["build"]);
        for args in [
            &["job", "show", "dl", "--script"][..],
            &["job", "enter", "dl"],
        ] {
            let o = xin(dir, args);
            assert!(
                !o.status.success()
                    && text(&o)
                        .contains(&format!("dl is a leaf ({state}): no script; `xin job log")),
                "{args:?}: {}",
                text(&o)
            );
        }
    }
    let o = xin(dir, &["job", "show", "dl"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("state    failed: ") && out.contains("gone.txt"),
        "{out}"
    );
    let o = xin(dir, &["job", "show", "dl", "--json"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("\"state\": \"failed\"") && out.contains("\"why\": \""),
        "{out}"
    );

    // So is an ingest whose path isn't there.
    project(dir, &[("j", "r1", "echo > f")]);
    fs_err::remove_file(dir.join("r1")).unwrap();
    assert!(!xin(dir, &["build"]).status.success());
    let o = xin(dir, &["job", "show", "r1"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("state    failed: ") && out.contains("does not exist"),
        "{out}"
    );
}

/// `xin failed list` says why each kept attempt failed; `xin failed gc` deletes them only with
/// `--yes`.
#[test]
fn kept_attempts_have_their_reason() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("code", "r1", "echo a > f; exit 3"),
            ("signal", "r1", "echo b > f; kill -9 $$"),
        ],
    );
    assert!(!xin(dir, &["build"]).status.success());
    let list = || {
        let o = xin(dir, &["failed", "list"]);
        assert!(o.status.success(), "{}", text(&o));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let out = list();
    let reasons: std::collections::BTreeSet<&str> = out
        .lines()
        .map(|l| {
            let (rel, why) = l.split_once("  ").expect(l);
            assert!(dir.join(".xin/store").join(rel).is_dir(), "{l}");
            why
        })
        .collect();
    assert!(reasons.contains("exit 3"), "{out}");
    assert_eq!(reasons.len(), 2, "{out}");
    assert!(!out.contains('?'), "{out}");
    // Only said, then done.
    for args in [&["failed", "gc"][..], &["failed", "gc", "-n", "--yes"]] {
        let o = xin(dir, args);
        assert!(
            o.status.success() && text(&o).contains("failed:    2 attempt(s) would be removed"),
            "{}",
            text(&o)
        );
        assert_eq!(text(&o).contains("--yes"), args.len() == 2, "{}", text(&o));
    }
    assert_eq!(list(), out);
    let o = xin(dir, &["failed", "gc", "--yes"]);
    assert!(
        text(&o).contains("failed:    2 attempt(s) removed") && !text(&o).contains("--yes"),
        "{}",
        text(&o)
    );
    assert_eq!(list(), "no kept failures\n");
}

/// `xin job enter`: a shell in the sandbox of a job. A built one has copies of its outputs, a
/// failed one what its last attempt left, by job or by the attempt. The shell's exit status is
/// xin's.
#[test]
fn a_shell_in_a_jobs_sandbox() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("good", "r1", "cat $in_r > f"),
            ("bad", "r2", "echo partial > g; exit 3"),
        ],
    );
    xin(dir, &["build"]);
    let enter = |what: &str, commands: &str| {
        use std::io::Write;
        let mut c = std::process::Command::new(common::XIN)
            .args(["job", "enter", what])
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = c.stdin.take().unwrap();
        stdin.write_all(commands.as_bytes()).unwrap();
        drop(stdin);
        let o = c.wait_with_output().unwrap();
        (o.status.code(), text(&o))
    };
    // Its input, and its output: a copy that can be changed, and the result can't.
    let (code, out) = enter("good", "cat $in_r f\necho changed > f\ncat f\nexit 7\n");
    assert_eq!(code, Some(7), "{out}");
    assert!(out.contains("oneone") && out.contains("changed"), "{out}");
    let (_, out) = enter("good", "cat f\n");
    assert!(out.contains("one") && !out.contains("changed"), "{out}");

    let (code, out) = enter("bad", "cat g $in_r\n");
    assert!(out.contains("partial\ntwo"), "{out}");
    assert_eq!(code, Some(0), "{out}");
    let list = text(&xin(dir, &["failed", "list"]));
    let attempt = list.split_whitespace().next().unwrap();
    let (code, out) = enter(attempt, "cat g; exit 4\n");
    assert!(out.contains("partial"), "{out}");
    assert_eq!(code, Some(4), "{out}");

    let (code, out) = enter("goood", "");
    assert_eq!(code, Some(1), "{out}");
    assert!(
        out.contains("goood: not a job of any snapshot") && out.contains("good"),
        "{out}"
    );
}

/// `xin job image` (D-211): a directory with the sandbox of a job, whether it was built or
/// failed. What isn't a job of a snapshot, or has no sandbox, has none.
#[test]
fn an_image_of_a_jobs_sandbox() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("good", "r1", "cat $in_r > f"),
            ("bad", "r2", "echo partial > g; exit 3"),
        ],
    );
    xin(dir, &["build"]);
    for (job, script) in [("good", "cat $in_r > f"), ("bad", "echo partial")] {
        let o = xin(dir, &["job", "image", job, job, "--cpus", "2"]);
        assert!(o.status.success(), "{}", text(&o));
        assert_eq!(
            String::from_utf8_lossy(&o.stdout),
            format!("{job}/rewind-check\n")
        );
        let has = |file: &str| fs_err::read_to_string(dir.join(job).join(file)).unwrap();
        assert!(has("root/etc/xin/script").contains(script));
        assert!(has("rewind-check").contains("--cores 2"));
    }
    let o = xin(dir, &["job", "image", "good", "good"]);
    assert!(
        !o.status.success() && text(&o).contains("good"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["job", "image", "goood", "new"]);
    assert!(
        text(&o).contains("goood: not a job of any snapshot"),
        "{}",
        text(&o)
    );
    assert!(!dir.join("new").exists());
}
