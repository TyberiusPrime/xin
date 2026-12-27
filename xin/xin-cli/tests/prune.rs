//! `xin store pruned-clone` through the `xin` binary.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

use std::path::{Path, PathBuf};

use common::{project, text, xin};
use fs_err as fs;

#[test]
fn a_pruned_clone_builds_its_targets_and_nothing_else() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // An earlier version, whose results the clone must not carry.
    project(
        dir,
        &[
            ("a", "r1", "echo old; cat $in_r > f"),
            ("b", "r2", "cat $in_r > f"),
            ("c", "a", "cat $in_r/f $in_r/f > g"),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    project(
        dir,
        &[
            ("a", "r1", "echo new; cat $in_r > f"),
            ("b", "r2", "cat $in_r > f"),
            ("c", "a", "cat $in_r/f $in_r/f > g"),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    // `c` needs `a`, its input `r1` and the base: four of the six jobs.
    let o = xin(dir, &["store", "pruned-clone", "pruned", "c"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains(": snapshot ") && out.contains(", 4 of 6 job(s), what c needs"),
        "{out}"
    );
    assert!(out.contains("2 execution record(s)"), "{out}");

    // One snapshot, cut from the latest build's.
    let o = xin(dir, &["--store", "pruned", "snapshot", "list"]);
    let list = text(&o);
    assert!(o.status.success(), "{list}");
    let head = text(&xin(dir, &["snapshot", "list"]));
    // `BUILD STARTED (UTC)  SNAPSHOT …`: the time is two words.
    let snap = |t: &str| {
        t.lines()
            .last()
            .unwrap()
            .split_whitespace()
            .nth(2)
            .unwrap()
            .to_owned()
    };
    assert_eq!(list.lines().count(), 2, "{list}");
    assert!(
        out.contains(&format!(
            "snapshot {} (cut from {})",
            snap(&list),
            snap(&head)
        )),
        "{out}\n{list}\n{head}"
    );

    // As the project's store: `c` is all there (nothing runs), `b` is not (it runs).
    fs::rename(dir.join(".xin/store"), dir.join("full")).unwrap();
    fs::rename(dir.join("pruned"), dir.join(".xin/store")).unwrap();
    let o = xin(dir, &["build", "c"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(!out.contains("built "), "{out}");
    let o = xin(dir, &["build", "b"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("built ") && out.contains(" b"),
        "{out}"
    );
    // Its snapshot's view is what was cloned: `c`, not the plain build's `b` and `c`.
    let o = xin(dir, &["snapshot", "link", "HEAD~1", "view"]);
    assert!(
        text(&o).contains("view/: 1 entry of snapshot"),
        "{}",
        text(&o)
    );
    // The log of `a`'s run came along.
    let o = xin(dir, &["job", "log", "a", "--stdout"]);
    assert_eq!(String::from_utf8_lossy(&o.stdout), "new\n", "{}", text(&o));
}

#[test]
fn a_pruned_clone_needs_every_result() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("ok", "r1", "cat $in_r > f"),
            ("bad", "r1", "exit 1"),
            ("after", "bad", "cat $in_r/f > g"),
        ],
    );
    assert!(!xin(dir, &["build"]).status.success());
    let o = xin(dir, &["store", "pruned-clone", "pruned", "after"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(
        out.contains("for 2 job(s) the clone needs: after (skipped), bad (failed)"),
        "{out}"
    );
    assert!(!dir.join("pruned").exists());
    // What the failure doesn't touch can be cloned.
    let o = xin(dir, &["store", "pruned-clone", "pruned", "ok"]);
    assert!(o.status.success(), "{}", text(&o));
}

#[test]
fn references_stay_references_unless_ingested() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    fs::create_dir(dir.join("data")).unwrap();
    fs::write(dir.join("data/x"), "1").unwrap();
    fs::write(dir.join("more"), "m").unwrap();
    fs::write(
        dir.join("xin.json"),
        r#"{"xin": 1, "nodes": {"base": {"kind": "ingest", "drv": {"path": "base"}},
            "raw": {"kind": "reference", "drv": {"path": "data"}},
            "more": {"kind": "reference", "drv": {"path": "more"}},
            "c": {"kind": "build", "drv": {"base": "base", "inputs": {"r": "raw"}, "script": "cat $in_r/x > f"}},
            "d": {"kind": "build", "drv": {"base": "base", "inputs": {"r": "more"}, "script": "cat $in_r > f"}}}}"#,
    )
    .unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let stubs = |store: &str| -> usize {
        let mut n = 0;
        for sh in fs::read_dir(dir.join(store).join("o")).unwrap() {
            for e in fs::read_dir(sh.unwrap().path()).unwrap() {
                n += usize::from(e.unwrap().file_type().unwrap().is_symlink());
            }
        }
        n
    };

    // Kept as a reference: the stub, and the report says where the data is.
    let o = xin(dir, &["store", "pruned-clone", "kept", "c"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    // Of the two pins, the one `c` used: in the lock the clone's snapshot keeps.
    assert!(
        out.contains("1 of 2 lock pin(s), the ones these jobs used"),
        "{out}"
    );
    let result = fs::read_dir(dir.join("kept/s"))
        .unwrap()
        .flat_map(|sh| fs::read_dir(sh.unwrap().path()).unwrap())
        .map(|e| e.unwrap().path())
        .find(|p| p.to_string_lossy().ends_with(".result.json"))
        .unwrap();
    let result = fs::read_to_string(result).unwrap();
    let at =
        result.find("\"config_after\": \"oh_").expect(&result) + "\"config_after\": \"oh_".len();
    let hex = &result[at..at + 64];
    let lock = fs::read_to_string(dir.join("kept/o").join(&hex[..2]).join(hex)).unwrap();
    assert_eq!(lock.matches("\"key\"").count(), 1, "{lock}");
    assert!(
        lock.contains("\"path\": \"data\"") && !lock.contains("\"more\""),
        "{lock}"
    );
    assert!(
        out.contains("1 reference(s): their data is not in the store") && out.contains("/data\n"),
        "{out}"
    );
    assert_eq!(stubs("kept"), 1);

    // Ingested: the data is in the store.
    let o = xin(
        dir,
        &["store", "pruned-clone", "whole", "c", "--ingest-references"],
    );
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("1 reference(s) ingested"), "{out}");
    assert_eq!(stubs("whole"), 0);

    // Only the content the build read.
    fs::write(dir.join("data/x"), "2").unwrap();
    let o = xin(
        dir,
        &["store", "pruned-clone", "late", "c", "--ingest-references"],
    );
    let out = text(&o);
    assert!(
        !o.status.success() && out.contains("the data changed since the build read it"),
        "{out}"
    );
    assert!(!dir.join("late").exists());
}

/// D-113: `xin store gc --prune` removes the pins only pruned snapshots used, and says so; a dry run
/// changes nothing.
#[test]
fn prune_forgets_pins_only_pruned_snapshots_used() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for n in ["a", "b"] {
        fs::write(dir.join(format!("{n}.txt")), n).unwrap();
    }
    let graph = |ids: &[&str]| {
        let nodes: Vec<String> = ids
            .iter()
            .map(|n| {
                format!(
                    r#""{n}": {{"kind": "fetch", "drv": {{"url": "file://{}/{n}.txt"}}}}"#,
                    dir.display()
                )
            })
            .collect();
        fs::write(
            dir.join("xin.json"),
            format!(r#"{{"xin": 1, "nodes": {{{}}}}}"#, nodes.join(", ")),
        )
        .unwrap();
    };
    // The old snapshot fetched a and b, the new one only a.
    graph(&["a", "b"]);
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let cut = jiff::tz::TimeZone::UTC
        .to_datetime(jiff::Timestamp::now())
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    graph(&["a"]);
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let lock = fs::read_to_string(dir.join("xin.lock")).unwrap();
    assert!(lock.contains("b.txt") && lock.contains("a.txt"), "{lock}");

    let o = xin(dir, &["store", "gc", "--prune", "-v", "--before", &cut]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains(
            "pins:      2 in xin.lock, 1 would be removed (used only by pruned snapshots)"
        ),
        "{out}"
    );
    assert!(out.contains("  fetch  b"), "{out}");
    assert_eq!(fs::read_to_string(dir.join("xin.lock")).unwrap(), lock);

    // --keep-pins: the history goes, the lock stays.
    let o = xin(
        dir,
        &[
            "store",
            "gc",
            "--prune",
            "-y",
            "--keep-pins",
            "--before",
            &cut,
        ],
    );
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("pins:      kept (--keep-pins)")
            && out.contains("pruned:    1 of 2 snapshot(s) forgotten")
            && !out.contains("dry run"),
        "{out}"
    );
    assert_eq!(fs::read_to_string(dir.join("xin.lock")).unwrap(), lock);

    // The same when the graph says so (the retention is HEAD's).
    let json = dir.join("xin.json");
    let plain = fs::read_to_string(&json).unwrap();
    let kept = plain.replacen(
        "\"nodes\"",
        "\"retention\": {\"prune_pins\": false}, \"nodes\"",
        1,
    );
    fs::write(&json, kept).unwrap();
    assert!(xin(dir, &["build"]).status.success());
    let out = text(&xin(
        dir,
        &["store", "gc", "--prune", "-y", "--before", &cut],
    ));
    assert!(out.contains("pins:      kept"), "{out}");
    assert_eq!(fs::read_to_string(dir.join("xin.lock")).unwrap(), lock);
    fs::write(&json, plain).unwrap();
    assert!(xin(dir, &["build"]).status.success());

    // Without: the pins that only the pruned snapshot used go too, also when it is gone already.
    let o = xin(dir, &["store", "gc", "--prune", "-y", "--before", &cut]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("pins:      2 in xin.lock, 1 removed (used only by pruned snapshots)"),
        "{out}"
    );
    let after = fs::read_to_string(dir.join("xin.lock")).unwrap();
    assert!(
        after.contains("a.txt") && !after.contains("b.txt"),
        "{after}"
    );
    // Nothing more to forget.
    let out = text(&xin(
        dir,
        &["store", "gc", "--prune", "-n", "--before", &cut],
    ));
    assert!(
        out.contains("pins:      1 in xin.lock, 0 would be removed"),
        "{out}"
    );
}

/// Make a clone of `targets` that leaves out the outputs of `kinds` the project's store (the
/// full one goes to `full/`), and start without a result view.
fn clone_without(dir: &Path, kinds: &str, targets: &[&str]) -> String {
    let mut args = vec!["store", "pruned-clone", "--leave-out", kinds, "kit"];
    args.extend(targets);
    let o = xin(dir, &args);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    fs::rename(dir.join(".xin/store"), dir.join("full")).unwrap();
    fs::rename(dir.join("kit"), dir.join(".xin/store")).unwrap();
    if dir.join("results").exists() {
        fs::remove_dir_all(dir.join("results")).unwrap();
    }
    out
}

/// The store path of `job`'s output (`xin job show`), relative to the project.
fn output_of(dir: &Path, job: &str) -> PathBuf {
    let o = xin(dir, &["job", "show", job]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let line = out.lines().find(|l| l.starts_with("outputs ")).expect(&out);
    // `outputs  out  <path>`, maybe followed by `(not in the store)`.
    dir.join(line.split_whitespace().nth(2).unwrap())
}

/// Its manifest, next to where the object would be.
fn manifest_of(dir: &Path, object: &Path) -> PathBuf {
    dir.join(".xin/store/m").join(
        object
            .strip_prefix(dir.join(".xin/store/o"))
            .unwrap()
            .with_extension("json"),
    )
}

#[test]
fn a_build_in_a_clone_without_build_outputs_reproduces_them() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("a", "r1", "cat $in_r > f"),
            ("c", "a", "cat $in_r/f $in_r/f > g"),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = clone_without(dir, "builds", &["c"]);
    assert!(out.contains("2 job output(s) left out"), "{out}");

    // The job outputs are manifests only; the inputs are there.
    for job in ["a", "c"] {
        let object = output_of(dir, job);
        assert!(!object.exists(), "{job}: {}", object.display());
        assert!(manifest_of(dir, &object).exists(), "{job}");
    }

    // What reads only results, records and manifests works without the data.
    let o = xin(dir, &["check", "report"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("2 jobs not run again yet"), "{out}");
    let o = xin(dir, &["job", "diff", "c", "--conflict"]);
    assert!(
        text(&o).contains("no run gave other outputs"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["snapshot", "link", "HEAD", "view"]);
    assert!(text(&o).contains("view/: 0 entries"), "{}", text(&o));
    // GC leaves the manifests of what isn't there alone.
    let o = xin(dir, &["store", "gc"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(manifest_of(dir, &output_of(dir, "c")).exists());

    // It clones leaving them out again, not as a full clone: the data isn't here.
    let o = xin(
        dir,
        &[
            "store",
            "pruned-clone",
            "--leave-out",
            "builds",
            "again",
            "c",
        ],
    );
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["store", "pruned-clone", "full-again", "c"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(
        out.contains("only described (a clone that left them out?): the outputs of a, c"),
        "{out}"
    );
    assert!(!dir.join("full-again").exists());

    // A plain build runs both jobs again, gets their results, and puts them back.
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    for job in ["a", "c"] {
        assert!(
            out.lines()
                .any(|l| l.starts_with(&format!("built     {job} "))
                    && l.ends_with("same output as before)")),
            "{job}: {out}"
        );
    }
    assert_eq!(
        fs::read_to_string(dir.join("results/c/g")).unwrap(),
        "oneone"
    );

    // The author's run and this one: both reproduced, nothing left for `xin check`.
    let o = xin(dir, &["check", "report"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(!out.contains("not run again yet"), "{out}");
    let o = xin(dir, &["check"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("2 reproduced before"), "{out}");
    // Now it holds everything: a full clone works.
    let o = xin(dir, &["store", "pruned-clone", "full-again", "c"]);
    assert!(o.status.success(), "{}", text(&o));
}

#[test]
fn a_build_that_finds_a_conflict_runs_nothing_that_uses_it() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("rand", "r1", "head -c 16 /dev/urandom > noise"),
            ("after", "rand", "cat $in_r/noise > f"),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    clone_without(dir, "builds", &["after"]);

    // `rand` gives other bytes: a conflict. `after` must not run on them: they aren't
    // `rand`'s result, and a view of them would look like one.
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(out.contains("CONFLICT"), "{out}");
    // after is known, its bytes pruned: made again, it needs rand's, which come out other.
    assert!(
        out.contains("FAILED    after")
            && out.contains("its input rand had to run again")
            && out.contains("it gave other outputs"),
        "{out}"
    );
    assert!(!dir.join("results").exists(), "{out}");
    let o = xin(dir, &["job", "diff", "rand", "--conflict"]);
    assert!(text(&o).contains("differs: noise"), "{}", text(&o));

    // The next build finds the conflict at once.
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(out.contains("BLOCKED   rand"), "{out}");

    // A clone that leaves out a conflicted job's outputs would stop there: refused.
    let o = xin(
        dir,
        &[
            "store",
            "pruned-clone",
            "--leave-out",
            "builds",
            "again",
            "--snap",
            "HEAD~2",
            "after",
        ],
    );
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(
        out.contains("Make them deterministic") && out.contains("rand"),
        "{out}"
    );
    assert!(!dir.join("again").exists());
}

#[test]
fn a_clone_without_downloads_downloads_them_again_and_compares() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    let served = dir.join("served");
    fs::write(&served, "data").unwrap();
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap().replace(
        r#""nodes": {"#,
        &format!(
            r#""nodes": {{"src": {{"kind": "fetch", "drv": {{"url": "file://{}"}}}}, "use": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "src"}}, "script": "cat $in_r $in_r > f"}}}},"#,
            served.display()
        ),
    );
    fs::write(dir.join("xin.json"), graph).unwrap();
    let o = xin(dir, &["build", "use"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = clone_without(dir, "builds,fetches", &["use"]);
    assert!(out.contains("2 job output(s) left out"), "{out}");
    assert!(!output_of(dir, "use").exists());

    // The source serves other content: the download isn't its pin, nothing is built.
    fs::write(&served, "other").unwrap();
    let o = xin(dir, &["build", "use"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(!out.contains("built     use"), "{out}");

    // It serves the pinned content again: downloaded, then built and compared.
    fs::write(&served, "data").unwrap();
    let o = xin(dir, &["build", "use"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("fetched   src"), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("built     use ") && l.ends_with("same output as before)")),
        "{out}"
    );
}

#[test]
fn a_clone_without_its_data_is_checked_against_the_data_brought() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    fs::create_dir_all(dir.join("big")).unwrap();
    fs::write(dir.join("big/a"), "a").unwrap();
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap().replace(
        r#""nodes": {"#,
        r#""nodes": {"big": {"kind": "reference", "drv": {"path": "big"}}, "use": {"kind": "build", "drv": {"base": "base", "inputs": {"r": "r1", "big": "big"}, "script": "cat $in_r $in_big/a > f"}},"#,
    );
    fs::write(dir.join("xin.json"), graph).unwrap();
    let o = xin(dir, &["build", "use"]);
    assert!(o.status.success(), "{}", text(&o));

    let o = xin(
        dir,
        &[
            "store",
            "pruned-clone",
            "--leave-out",
            "references",
            "--ingest-references",
            "x",
            "use",
        ],
    );
    assert!(text(&o).contains("one or the other"), "{}", text(&o));
    let out = clone_without(dir, "builds,ingests,references", &["use"]);
    assert!(out.contains("4 job output(s) left out"), "{out}");
    assert!(!out.contains("reference(s)"), "{out}");

    // The data, brought along otherwise: other content first, then the build's.
    fs::write(dir.join("r1"), "not one").unwrap();
    let o = xin(dir, &["check", "--include", "ingests,references"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(out.contains("DIFFERS   r1"), "{out}");
    assert!(out.contains("same      big"), "{out}");
    assert!(out.contains("skipped   use: its input r1 differs"), "{out}");

    fs::write(dir.join("r1"), "one").unwrap();
    let o = xin(dir, &["check", "--include", "ingests,references"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    for job in ["r1", "big", "base", "use"] {
        assert!(out.contains(&format!("same      {job} ")), "{job}: {out}");
    }
    assert_eq!(
        fs::read_to_string(output_of(dir, "use").join("f")).unwrap(),
        "onea"
    );
}
