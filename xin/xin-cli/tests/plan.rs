//! `xin build -n` (D-147): what a build would do, and that it does nothing. Needs the sandbox
//! for the real builds it is compared with: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

use std::path::Path;

use common::{text, xin};
use fs_err as fs;

/// A busybox base, `r1`, a job `lab/x` placed in the shared store `lab`, and `y` after it.
fn project(dir: &Path, lab: &Path) {
    common::project(dir, &[]);
    let json = format!(
        r#"{{"xin": 1, "stores": [{{"name": "lab", "path": "{}"}}], "nodes": {{
"base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
"r1": {{"kind": "ingest", "drv": {{"path": "r1"}}}},
"lab/x": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "r1"}}, "script": "cat $in_r > f"}}, "meta": {{"store": "lab"}}}},
"y": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"x": "lab/x"}}, "script": "cat $in_x/f > g"}}}}
}}}}"#,
        lab.display()
    );
    fs::write(dir.join("xin.json"), json).unwrap();
}

#[test]
fn a_dry_run_says_what_comes_from_where_and_writes_nothing() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let lab = tmp.path().join("lab");
    let o = xin(
        tmp.path(),
        &["store", "init", "--shared", lab.to_str().unwrap()],
    );
    assert!(o.status.success(), "{}", text(&o));
    // Another project builds lab/x into lab.
    let (one, two) = (tmp.path().join("one"), tmp.path().join("two"));
    for d in [&one, &two] {
        fs::create_dir(d).unwrap();
        project(d, &lab);
    }
    let o = xin(&one, &["build", "--no-status", "lab/x"]);
    assert!(o.status.success(), "{}", text(&o));

    // A new project: no store yet, and -n makes none.
    let o = xin(&two, &["build", "-n"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(2), "{t}");
    assert!(!two.join(".xin").exists(), "{t}");
    // Fenced off from writing (Landlock): a kernel without it would say so here.
    assert!(!t.contains("can't fence itself off"), "{t}");
    assert!(t.contains("ingest    base"), "{t}");
    assert!(t.contains("glue      lab/x  from store lab"), "{t}");
    assert!(t.contains("run       y"), "{t}");
    assert!(t.contains("--- xin build would (nothing was done):"), "{t}");

    // Built: nothing to do.
    let o = xin(&two, &["build", "--no-status"]);
    assert!(o.status.success(), "{}", text(&o));
    let lock = fs::read(two.join("xin.lock")).ok();
    let o = xin(&two, &["build", "-n"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(0), "{t}");
    assert!(t.contains("    have 4 nodes here"), "{t}");

    // A source changes: its job runs, and what follows is unknown until then.
    fs::write(two.join("r1"), "changed").unwrap();
    let o = xin(&two, &["build", "-n"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(2), "{t}");
    assert!(t.contains("ingest    r1  (new content)"), "{t}");
    // Glued from lab, never run here: no time from before.
    assert!(t.contains("run       lab/x\n"), "{t}");
    assert!(
        t.contains("only then know the rest: 1 node waits for those"),
        "{t}"
    );
    assert!(!t.contains("run       y"), "{t}");
    // …and nothing was written: the lock file, the stat cache (r1 is read again).
    assert_eq!(fs::read(two.join("xin.lock")).ok(), lock);
    let o = xin(&two, &["build", "-n"]);
    assert!(text(&o).contains("ingest    r1  (new content)"));
}

/// Which graph a dry run plans with: `xin.json`, next to a program given with `--file` or here.
/// It doesn't run the program, and says when that is newer than its graph.
#[test]
fn the_graph_a_dry_run_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let run = |args: &[&str]| {
        let o = xin(dir, &[&["build", "-n"], args].concat());
        (o.status.code(), text(&o))
    };
    let (code, out) = run(&[]);
    assert!(
        code == Some(1) && out.contains("no graph file (`xin.json`) here: `xin eval` writes it"),
        "{out}"
    );
    fs::write(dir.join("xinfile.py"), "raise SystemExit('ran')\n").unwrap();
    fs::create_dir(dir.join("sub")).unwrap();
    for (args, json, program) in [
        (&[][..], "xin.json", "xinfile.py"),
        (&["-f", "sub/x.py"], "sub/xin.json", "sub/x.py"),
    ] {
        let (code, out) = run(args);
        let says = format!("{json}: no graph yet; `xin eval` runs {program} and writes it");
        assert!(code == Some(1) && out.contains(&says), "{out}");
    }

    let graph = r#"{"xin": 1, "nodes": {"dl": {"kind": "fetch", "drv": {"url": "https://example.org/x"}}}}"#;
    fs::write(dir.join("xin.json"), graph).unwrap();
    fs::write(dir.join("other.json"), graph.replace("dl", "other")).unwrap();
    // The program as old as the graph, then older, then newer.
    let at = |f: &str, secs: u64| {
        let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let f = fs::File::options().write(true).open(dir.join(f)).unwrap();
        f.into_parts().0.set_modified(t).unwrap();
    };
    at("xin.json", 1_000_000_000);
    for (secs, warns) in [
        (1_000_000_000, false),
        (999_999_999, false),
        (1_000_000_001, true),
    ] {
        at("xinfile.py", secs);
        let (code, out) = run(&[]);
        assert_eq!(code, Some(2), "{out}");
        assert!(out.contains("fetch     dl"), "{out}");
        assert_eq!(
            out.contains("changed after xin.json was written"),
            warns,
            "{out}"
        );
        assert!(!out.contains("permission denied"), "{out}");
    }
    // A graph file is no program: nothing to compare it with. `-q`: only the summary.
    let (code, out) = run(&["-f", "other.json", "-q"]);
    assert_eq!(
        (code, &out[..]),
        (
            Some(2),
            "--- xin build would (nothing was done):\n    fetch 1 node\n"
        )
    );
}
