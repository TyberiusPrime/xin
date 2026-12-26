//! `xin job accessed`: what a traced job used of its inputs; and `xin job log` of what never ran.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

use common::{project, text, xin};
use fs_err as fs;

#[test]
fn a_traced_job_says_what_it_used() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("dir", "r1", "echo a > used; echo b > unused"),
            ("untraced", "r1", "echo > f"),
        ],
    );
    let json = fs::read_to_string(dir.join("xin.json")).unwrap();
    let job = r#""nodes": {"t": {"kind": "build", "drv": {"base": "base",
        "inputs": {"d": "dir", "l": ["r1", "r2"], "m": {"k": "r2"}},
        "script": "cat $in_d/used > f"}, "meta": {"trace": true}},"#;
    fs::write(dir.join("xin.json"), json.replacen(r#""nodes": {"#, job, 1)).unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    let o = xin(dir, &["job", "accessed", "t"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.starts_with("traced run of t (ih_"), "{out}");
    let row = |name: &str| -> Vec<&str> {
        out.lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>())
            .find(|w| w.first() == Some(&name))
            .unwrap_or_else(|| panic!("{name}: {out}"))
    };
    assert_eq!(row("d")[1], "1", "one of its files was opened: {out}");
    for unused in ["l[0]", "l[1]", "m.k"] {
        assert_eq!(row(unused)[1..3], ["-", "-"], "{out}");
    }
    assert_ne!(row("(base)")[1], "-", "the shell comes from there: {out}");
    assert!(row("d")[3].starts_with("oh_"), "{out}");
    // Everything is an input here, and the paths weren't asked for.
    assert!(
        !out.contains("runtime dependencies") && !out.contains("\n      used\n"),
        "{out}"
    );
    let calls = out.split_once(" UTC: ").unwrap().1;
    let calls: u32 = calls.split(' ').next().unwrap().parse().unwrap();
    assert!(calls > 1, "{out}");
    assert!(
        out.contains("not used: l[0], l[1], m.k\n") && out.contains("Nothing in them was opened"),
        "{out}"
    );
    // With the paths; and by the object it made.
    let o = xin(dir, &["job", "accessed", "t:out", "--paths"]);
    let out = text(&o);
    assert!(
        out.contains("\n      used\n")
            && !out.contains("\n      unused\n")
            && !out.contains(" more\n"),
        "{out}"
    );

    let o = xin(dir, &["job", "accessed", "untraced"]);
    assert!(
        !o.status.success() && text(&o).contains(": no traced run. Set \"trace\": true"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["job", "accessed", "r1"]);
    assert!(
        !o.status.success() && text(&o).contains("no job produced it"),
        "{}",
        text(&o)
    );
}

#[test]
fn logs_of_what_never_ran() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("bad", "r1", "exit 1"),
            ("after", "bad", "echo > f"),
            ("good", "r1", "echo > f"),
        ],
    );
    let json = fs::read_to_string(dir.join("xin.json")).unwrap();
    let node = r#""nodes": {"ref": {"kind": "reference", "drv": {"path": "r2"}}, "u": {"kind": "build", "drv": {"base": "base", "inputs": {"r": "ref"}, "script": "echo > f"}},"#;
    fs::write(
        dir.join("xin.json"),
        json.replacen(r#""nodes": {"#, node, 1),
    )
    .unwrap();
    assert!(!xin(dir, &["build"]).status.success());
    let log = |what: &str| {
        let o = xin(dir, &["job", "log", what]);
        (o.status.success(), text(&o))
    };

    let (ok, out) = log("r1");
    assert!(
        ok && out.contains("r1 is an ingest node: xin copied it in, nothing ran")
            && out.contains("/r1  (this content first seen there ")
            && out.contains(", new content)"),
        "{out}"
    );
    let (ok, out) = log("ref");
    assert!(
        ok && out.contains("ref is a reference node: xin uses the data where it is")
            && out.contains(&format!("at        {}", dir.join("r2").display()))
            && out.contains(", newly pinned)"),
        "{out}"
    );
    let (ok, out) = log("after");
    assert!(
        !ok && out.contains("after") && out.contains("has no log: it was skipped in snapshot"),
        "{out}"
    );
    let (ok, out) = log("good:nope");
    assert!(
        !ok && out.contains("good has no output \"nope\"; pick one with good:<output> (out)"),
        "{out}"
    );
    let (ok, out) = log("oh_0000000000");
    assert!(!ok && out.contains("nothing in the store matches"), "{out}");
    let o = xin(dir, &["job", "log", "good", "--run", "7"]);
    assert!(
        !o.status.success()
            && text(&o).contains("there is no run 7: good has 1 run(s), numbered 1 to 1"),
        "{}",
        text(&o)
    );
}

/// More files than the record keeps the paths of: all are counted, and `--paths` says how many
/// it leaves out. One unused input is an `it`.
#[test]
fn more_paths_than_are_kept() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    fs::create_dir(dir.join("many")).unwrap();
    for i in 0..1010 {
        fs::write(dir.join(format!("many/{i}")), "x").unwrap();
    }
    let json = fs::read_to_string(dir.join("xin.json")).unwrap();
    let job = r#""nodes": {"many": {"kind": "ingest", "drv": {"path": "many"}},
        "t": {"kind": "build", "drv": {"base": "base", "inputs": {"m": "many", "r": "r1"},
        "script": "cat $in_m/* > f"}, "meta": {"trace": true}},"#;
    fs::write(dir.join("xin.json"), json.replacen(r#""nodes": {"#, job, 1)).unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["job", "accessed", "t", "--paths"]);
    let out = text(&o);
    let row = out
        .lines()
        .find(|l| l.starts_with("  m "))
        .unwrap_or_else(|| panic!("{out}"));
    let opened: usize = row.split_whitespace().nth(1).unwrap().parse().unwrap();
    assert!(opened >= 1010, "{row}");
    let of_m = out.split_once(row).unwrap().1;
    let kept = of_m
        .lines()
        .skip(1)
        .take_while(|l| l.starts_with("      ") && !l.contains('…'))
        .count();
    assert_eq!(kept, 1000);
    assert!(
        of_m.contains(&format!("\n      … and {} more\n", opened - kept)),
        "{row}"
    );
    assert!(
        out.contains("not used: r\n  Nothing in it was opened"),
        "{row}"
    );
}
