//! `xin store forget`, `gc`, `locations`, `list` and `upgrade`, and what the shell completes from
//! the graph.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

use std::path::Path;
use std::process::Command;

use common::{XIN, project, text, xin};
use fs_err as fs;

fn skip() -> bool {
    std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some()
}

/// The output of a command that succeeds, or fails.
fn run(dir: &Path, success: bool, args: &[&str]) -> String {
    let o = xin(dir, args);
    assert_eq!(o.status.success(), success, "{args:?}: {}", text(&o));
    text(&o)
}

/// Add top-level fields to the project's graph.
fn declare(dir: &Path, fields: &str) {
    let json = fs::read_to_string(dir.join("xin.json")).unwrap();
    let json = json.replacen(r#"{"xin": 1, "#, &format!(r#"{{"xin": 1, {fields}, "#), 1);
    fs::write(dir.join("xin.json"), json).unwrap();
}

#[test]
fn forget_by_export_glob_and_name() {
    if skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // No build yet: nothing to match a glob against.
    project(dir, &[]);
    fs::create_dir(dir.join(".xin")).unwrap();
    run(dir, true, &["store", "init", ".xin/store"]);
    let out = run(dir, false, &["store", "forget", "qc/*"]);
    assert!(
        out.contains("qc/*: a glob needs a build to match against (none yet)"),
        "{out}"
    );

    project(
        dir,
        &[
            ("qc/a", "r1", "echo a > f"),
            ("qc/b", "r1", "echo b > f"),
            ("c", "r1", "echo c > f"),
            ("d", "r1", "echo d > f"),
            ("bad", "r1", "exit 1"),
        ],
    );
    declare(
        dir,
        r#""exports": {"default": {"qc/a": ["out"], "qc/b": ["out"], "c": ["out"], "d": ["out"], "bad": ["out"]}, "some": {"c": ["out"], "d": ["out"]}}"#,
    );
    let out = run(dir, false, &["build"]);
    assert!(out.contains("FAILED    bad"), "{out}");
    let went = |out: &str, verb: &str| -> std::collections::BTreeSet<String> {
        out.lines()
            .filter_map(|l| l.strip_prefix(verb))
            .map(|l| l.split_whitespace().next().unwrap().to_owned())
            .collect()
    };
    let out = run(dir, true, &["store", "forget", "-n", "qc/*"]);
    assert_eq!(
        went(&out, "would go "),
        ["qc/a", "qc/b"].map(String::from).into(),
        "{out}"
    );
    assert!(
        out.contains("(dry run: nothing removed; names and globs from snapshot "),
        "{out}"
    );
    let out = run(dir, true, &["store", "forget", "-n", "some"]);
    assert_eq!(
        went(&out, "would go "),
        ["c", "d"].map(String::from).into(),
        "{out}"
    );
    let out = run(dir, true, &["store", "forget", "qc/*"]);
    assert_eq!(
        went(&out, "forgot    "),
        ["qc/a", "qc/b"].map(String::from).into(),
        "{out}"
    );
    assert!(
        !out.contains("dry run") && !out.contains("is not here"),
        "{out}"
    );
    // Again: they are gone. The job that failed never had a result.
    let out = run(dir, true, &["store", "forget", "qc/*", "bad"]);
    assert_eq!(out.matches(" is not here").count(), 2, "{out}");
    assert!(out.contains("bad: no result in this store"), "{out}");
}

#[test]
fn gc_says_what_it_did_with_roots_clones_and_partial_downloads() {
    if skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let t = fs::canonicalize(tmp.path()).unwrap();
    let (lab, p) = (t.join("lab"), t.join("p"));
    fs::create_dir(&p).unwrap();
    run(
        &t,
        true,
        &["store", "init", "--shared", lab.to_str().unwrap()],
    );
    project(&p, &[("x", "r1", "cat $in_r > f")]);
    declare(
        &p,
        &format!(
            r#""stores": [{{"name": "lab", "path": "{0}"}}, {{"name": "old", "path": "{0}"}}, {{"name": "older", "path": "{0}"}}]"#,
            lab.display()
        ),
    );
    let json = fs::read_to_string(p.join("xin.json")).unwrap();
    let json = json.replacen(
        r#""script": "cat $in_r > f"}"#,
        r#""script": "cat $in_r > f"}, "meta": {"store": "lab"}"#,
        1,
    );
    fs::write(p.join("xin.json"), json).unwrap();
    run(&p, true, &["build"]);
    let out = run(&p, true, &["store", "list"]);
    assert!(out.contains("  (shared)  also named old, older"), "{out}");

    // A plain gc: nothing about what there is none of.
    let out = run(&p, true, &["store", "gc"]);
    for absent in [
        "retention:",
        "partial:",
        "nix roots:",
        "clone ",
        "dry run",
        "ingested:",
    ] {
        assert!(!out.contains(absent), "{absent}: {out}");
    }
    assert!(
        out.contains("roots:     refreshed in store lab (1 object(s))"),
        "{out}"
    );
    let out = run(&p, true, &["store", "gc", "-n"]);
    assert!(!out.contains("refreshed in store"), "{out}");

    // A partial download nobody works on.
    let partial = p.join(".xin/store/cache/partial");
    let oh = format!("oh_{}", "a".repeat(64));
    fs::create_dir_all(partial.join(&oh)).unwrap();
    fs::write(partial.join(format!("{oh}.lock")), "").unwrap();
    let out = run(&p, true, &["store", "gc", "-n"]);
    assert!(!out.contains("partial:"), "{out}");
    let out = run(&p, true, &["store", "gc"]);
    assert!(
        out.contains("partial:   1 unfinished download(s) removed"),
        "{out}"
    );

    // The project's root in the lab, stale or not.
    let in_lab = |args: &[&str]| {
        run(
            &t,
            true,
            &[&["--store", lab.to_str().unwrap()], args].concat(),
        )
    };
    let out = in_lab(&["store", "gc"]);
    assert!(
        out.contains("roots:     1 project(s) use this store, ") && !out.contains("still honoured"),
        "{out}"
    );
    let out = in_lab(&["store", "gc", "--stale-days=-1"]);
    assert!(
        out.contains("\n1 project root(s) not refreshed for -1 days; still honoured.")
            && out.contains(&format!(": {}", p.display())),
        "{out}"
    );
    assert!(!in_lab(&["store", "roots"]).contains("STALE"));
    assert!(!in_lab(&["store", "roots", "--stale-days=1"]).contains("STALE"));
    assert!(in_lab(&["store", "roots", "--stale-days=-1"]).contains(" (STALE)"));

    // A clone that is gone.
    let clone = t.join("clone");
    run(
        &p,
        true,
        &["snapshot", "clone", "HEAD", clone.to_str().unwrap()],
    );
    assert!(!run(&p, true, &["store", "gc", "-n"]).contains("is gone"));
    fs::remove_dir_all(&clone).unwrap();
    let out = run(&p, true, &["store", "gc", "-n"]);
    assert!(
        out.contains(&format!(
            "({}) is gone: its HEAD and history are kept",
            clone.display()
        )),
        "{out}"
    );
    let out = run(&p, true, &["store", "upgrade", ".xin/store"]);
    assert!(out.contains("already of the current format"), "{out}");
}

#[test]
fn locations_verified_and_made_so() {
    if skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let t = fs::canonicalize(tmp.path()).unwrap();
    let (lab, p) = (t.join("lab"), t.join("p"));
    fs::create_dir(&p).unwrap();
    run(
        &t,
        true,
        &["store", "init", "--shared", lab.to_str().unwrap()],
    );
    project(&p, &[("x", "r1", "echo x > f"), ("y", "r1", "echo y > f")]);
    declare(
        &p,
        &format!(
            r#""stores": [{{"name": "lab", "path": "{}"}}]"#,
            lab.display()
        ),
    );
    run(&p, true, &["build"]);
    let ok = "every job is where the graph wants it";
    let out = run(&p, true, &["store", "locations", "verify"]);
    assert_eq!(out.trim(), ok);
    let out = run(&p, true, &["store", "locations", "verify", "--all"]);
    assert!(
        out.contains("ok        x  wants (project)  held by: (project)\n") && out.contains(ok),
        "{out}"
    );
    let out = run(&p, true, &["store", "locations", "makeitso"]);
    assert!(
        out.contains("nothing to do: ") && !out.contains("snapshot"),
        "{out}"
    );

    let json = fs::read_to_string(p.join("xin.json")).unwrap();
    let json = json.replacen(
        r#""script": "echo x > f"}"#,
        r#""script": "echo x > f"}, "meta": {"store": "lab"}"#,
        1,
    );
    fs::write(p.join("xin.json"), json).unwrap();
    let out = run(&p, false, &["store", "locations", "verify"]);
    assert!(
        out.contains("MISPLACED x  wants lab  held by: (project)")
            && !out.contains(" y ")
            && !out.contains(ok),
        "{out}"
    );
    // Moved, in a snapshot of its own that has the moved job.
    let out = run(&p, true, &["store", "locations", "makeitso"]);
    assert!(
        out.contains("placed    x  (project) -> lab") && !out.contains("nothing to do"),
        "{out}"
    );
    let snap = out.split("snapshot ").nth(1).expect(&out)[..8].to_owned();
    let out = run(&p, true, &["snapshot", "show", &snap]);
    assert!(
        out.lines().any(|l| l.contains("placed") && l.contains('x')),
        "{out}"
    );
    run(&p, true, &["store", "locations", "verify"]);
}

/// Before the first build there is only the graph file to complete from.
#[test]
fn tab_completes_from_the_graph_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xin.json"),
        r#"{"xin": 1, "remotes": [{"name": "hub", "url": "http://h"}, {"name": "hut", "url": "http://t"}, {"name": "x", "url": "http://x"}],
"nodes": {"r1": {"kind": "ingest", "drv": {"path": "r1"}}}, "exports": {"figures": {"r1": ["out"]}}}"#,
    )
    .unwrap();
    let complete = |words: &[&str]| -> Vec<String> {
        let o = Command::new(XIN)
            .env("COMPLETE", "fish")
            .args(["--", "xin"])
            .args(words)
            .current_dir(dir)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(|l| l.split('\t').next().unwrap().to_owned())
            .collect()
    };
    assert_eq!(complete(&["push", "hu"]), ["hub", "hut"]);
    let jobs = complete(&["build", ""]);
    assert!(
        jobs.contains(&"r1".to_owned()) && jobs.contains(&"figures".to_owned()),
        "{jobs:?}"
    );
}

/// `RUST_BACKTRACE=1` or `RUST_LIB_BACKTRACE=1`: an error with its trace; else without.
#[test]
fn errors_have_a_trace_when_asked() {
    let tmp = tempfile::tempdir().unwrap();
    let out = |vars: &[(&str, &str)]| {
        let o = Command::new(XIN)
            .args(["build"])
            .env_remove("RUST_BACKTRACE")
            .env_remove("RUST_LIB_BACKTRACE")
            .envs(vars.iter().copied())
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert!(!o.status.success());
        text(&o)
    };
    let trace = "error trace (outermost first):";
    assert!(!out(&[]).contains(trace));
    assert!(!out(&[("RUST_BACKTRACE", "0")]).contains(trace));
    assert!(out(&[("RUST_BACKTRACE", "1")]).contains(trace));
    assert!(out(&[("RUST_LIB_BACKTRACE", "1")]).contains(trace));
}
