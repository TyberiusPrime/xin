//! `xin build --on` (D-211) through the `xin` binary: `XIN_SSH` is a script that runs the command
//! here, so the worker is another process with a directory of its own.
//!
//! What builds needs the sandbox: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not available.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

use common::{XIN, project, text};
use fs_err as fs;

/// A project in `dir/p` and a worker `big` in `dir/w`, with these other `settings`.
fn setup(dir: &Path, jobs: &[(&str, &str, &str)], settings: &str) {
    fs::create_dir_all(dir.join("p")).unwrap();
    project(&dir.join("p"), jobs);
    let ssh = dir.join("ssh");
    // As sshd does: the command in a shell. Each connection is noted.
    let bin = Path::new(XIN).parent().unwrap().display();
    fs::write(
        &ssh,
        format!(
            "#!/bin/sh\necho \"$1\" >> {0}/connections\nexport PATH={bin}:$PATH\nunset XIN_SCOPED\nexec sh -c \"$2\"\n",
            dir.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&ssh, PermissionsExt::from_mode(0o755)).unwrap();
    fs::write(
        dir.join("workers.toml"),
        format!(
            "[big]\nssh = \"me@big\"\ndir = \"{}/w\"\nspeed = 1\n{settings}",
            dir.display()
        ),
    )
    .unwrap();
}

fn xin(dir: &Path, args: &[&str]) -> Output {
    Command::new(XIN)
        .args(args)
        .current_dir(dir.join("p"))
        .env("XIN_SSH", dir.join("ssh"))
        .env("XIN_WORKERS_FILE", dir.join("workers.toml"))
        .output()
        .unwrap()
}

fn sandbox_tests() -> bool {
    std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_none()
}

fn objects(dir: &Path) -> usize {
    xin_store::Store::open_unleased(dir, None)
        .unwrap()
        .object_count()
}

/// The cleaning at the worker's end goes on after the build.
fn cleaned(store: &Path) {
    for _ in 0..500 {
        let s = xin_store::Store::open_unleased(store, None).unwrap();
        if s.other_leases() == 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("the worker goes on");
}

#[test]
fn jobs_run_on_a_worker_and_their_results_come_home() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let jobs = [
        ("w/a", "r1", "cat $in_r > f; echo from a"),
        ("w/b", "w/a", "cat $in_r/f > g; echo b >> g"),
        ("c", "w/b", "cat $in_r/g > h"),
    ];
    setup(dir, &jobs, "cpus = 1\n");
    let o = xin(dir, &["build", "--on", "big=w/*"]);
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    let line = |id: &str| {
        t.lines()
            .find(|l| l.starts_with("built") && l.contains(id))
            .unwrap_or_else(|| panic!("{id}: {t}"))
    };
    assert!(line("w/a").ends_with("(on big)"), "{t}");
    assert!(line("w/b").ends_with("(on big)"), "{t}");
    assert!(!line("c ").contains("big"), "{t}");
    assert!(t.contains("big: 2 jobs, "), "{t}");
    assert_eq!(
        fs::read_to_string(dir.join("p/results/c/h")).unwrap(),
        "oneb\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("connections")).unwrap(),
        "me@big\n"
    );
    let o = xin(dir, &["job", "log", "w/a"]);
    assert!(text(&o).contains("from a"), "{}", text(&o));
    // It is a cache: what was used stays, but no run.
    cleaned(&dir.join("w"));
    assert!(objects(&dir.join("w")) >= 4);
    assert_eq!(fs::read_dir(dir.join("w/x")).unwrap().count(), 0);

    // The same result as here: the same inputs and the same sandbox.
    fs::rename(dir.join("p/.xin"), dir.join("p/old")).unwrap();
    let here = text(&xin(dir, &["build"]));
    let id = |t: &str| {
        let l = t.lines().find(|l| l.contains("w/b  ")).unwrap();
        l.split_whitespace().nth(2).unwrap().to_owned()
    };
    assert_eq!(id(&here), id(&t));
}

#[test]
fn a_failure_there_says_where_and_has_its_logs() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    setup(
        dir,
        &[("w/a", "r1", "echo it broke >&2; exit 3")],
        "cache = \"0\"\n",
    );
    let o = xin(dir, &["build", "--on", "big=**"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(1), "{t}");
    assert!(t.contains("exit code 3 (on big)"), "{t}");
    assert!(t.contains("it broke"), "{t}");
    // `cache = "0"`: nothing stays.
    cleaned(&dir.join("w"));
    assert_eq!(objects(&dir.join("w")), 0);
}

#[test]
fn an_unknown_worker_is_an_error_before_anything_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("p")).unwrap();
    let o = xin(dir, &["build", "--on", "huge=w/*"]);
    let t = text(&o);
    assert!(!o.status.success());
    assert!(
        t.contains("no worker huge: add a [huge] table to ") && t.contains("workers.toml"),
        "{t}"
    );
}

#[test]
fn a_dry_run_says_what_would_be_sent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("p")).unwrap();
    setup_plain(dir);
    let o = xin(dir, &["build", "-n", "--on", "big=w/*"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(2), "{t}");
    assert!(
        t.contains(
            "of these, run 1 on big, sending at most 0 B, and what isn't here yet for 3 jobs"
        ),
        "{t}"
    );
    assert!(!dir.join("connections").exists(), "nobody was asked");
}

#[test]
fn a_dry_run_says_that_xin_chooses() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("p")).unwrap();
    setup_plain(dir);
    let o = xin(dir, &["build", "-n", "--on", "big=w/*", "--on", "big"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(2), "{t}");
    assert!(t.contains("of these, run 1 on big, "), "{t}");
    assert!(
        t.contains("run some on big if they would end sooner there"),
        "{t}"
    );
    // Too big for any machine here, and no failure: the worker may have as many.
    let file = dir.join("p/xin.json");
    let graph = fs::read_to_string(&file).unwrap().replace(
        r#""script": "here"}"#,
        r#""script": "here"}, "meta": {"resources": {"cpus": 99999}}"#,
    );
    fs::write(&file, graph).unwrap();
    let t = text(&xin(dir, &["build", "-n", "--on", "big"]));
    assert!(t.contains("run 1 on big, "), "{t}");
    let t = text(&xin(dir, &["build", "-n"]));
    assert!(t.contains("requests 99999 cpus"), "{t}");
    assert!(!dir.join("connections").exists(), "nobody was asked");
}

/// The jobs run here, and it is said why.
#[test]
fn a_worker_that_is_down_is_no_failure_if_xin_chooses() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    setup(dir, &[("a", "r1", "sleep 1; cat $in_r > f")], "");
    fs::write(dir.join("ssh"), "#!/bin/sh\necho no route >&2\nexit 255\n").unwrap();
    let o = xin(dir, &["build", "--on", "big"]);
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(t.contains("what it might have run runs here"), "{t}");
}

/// A graph over literals: `w/b` needs `w/a`, which is made there; `w/c` needs `here`.
fn setup_plain(dir: &Path) {
    fs::write(
        dir.join("workers.toml"),
        "[big]\nssh = \"big\"\ndir = \"/w\"\n",
    )
    .unwrap();
    let job = |id: &str, input: &str| {
        format!(
            r#""{id}": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"i": "{input}"}}, "script": "{id}"}}}}"#
        )
    };
    let jobs = [
        job("w/a", "base"),
        job("w/b", "w/a"),
        job("here", "base"),
        job("w/c", "here"),
    ];
    fs::write(
        dir.join("p/xin.json"),
        format!(
            r#"{{"xin": 1, "nodes": {{"base": {{"kind": "literal", "drv": {{"files": {{"f": "base"}}}}}}, {}}}}}"#,
            jobs.join(", ")
        ),
    )
    .unwrap();
}
