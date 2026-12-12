//! `xin store pruned-clone` through the `xin` binary.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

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
    project(dir, &[("a", "r1", "echo old; cat $in_r > f"), ("b", "r2", "cat $in_r > f"), ("c", "a", "cat $in_r/f $in_r/f > g")]);
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    project(dir, &[("a", "r1", "echo new; cat $in_r > f"), ("b", "r2", "cat $in_r > f"), ("c", "a", "cat $in_r/f $in_r/f > g")]);
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    // `c` needs `a`, its input `r1` and the base: four of the six jobs.
    let o = xin(dir, &["store", "pruned-clone", "pruned", "c"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains(": snapshot ") && out.contains(", 4 of 6 job(s), what c needs"), "{out}");
    assert!(out.contains("2 execution record(s)"), "{out}");

    // One snapshot, the latest build's.
    let o = xin(dir, &["--store", "pruned", "snapshot", "list"]);
    let list = text(&o);
    assert!(o.status.success(), "{list}");
    let head = text(&xin(dir, &["snapshot", "list"]));
    // `TIME (UTC)  SNAPSHOT …`: the time is two words.
    let snap = |t: &str| t.lines().last().unwrap().split_whitespace().nth(2).unwrap().to_owned();
    assert_eq!(list.lines().count(), 2, "{list}");
    assert_eq!(snap(&list), snap(&head), "{list}\n{head}");

    // As the project's store: `c` is all there (nothing runs), `b` is not (it runs).
    fs::rename(dir.join(".xin/store"), dir.join("full")).unwrap();
    fs::rename(dir.join("pruned"), dir.join(".xin/store")).unwrap();
    let o = xin(dir, &["build", "c"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(!out.contains("built "), "{out}");
    let o = xin(dir, &["build", "b"]);
    let out = text(&o);
    assert!(o.status.success() && out.contains("built ") && out.contains(" b"), "{out}");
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
    project(dir, &[("ok", "r1", "cat $in_r > f"), ("bad", "r1", "exit 1"), ("after", "bad", "cat $in_r/f > g")]);
    assert!(!xin(dir, &["build"]).status.success());
    let o = xin(dir, &["store", "pruned-clone", "pruned", "after"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(out.contains("for 2 job(s) the clone needs: after (skipped), bad (failed)"), "{out}");
    assert!(!dir.join("pruned").exists());
    // What the failure doesn't touch can be cloned.
    let o = xin(dir, &["store", "pruned-clone", "pruned", "ok"]);
    assert!(o.status.success(), "{}", text(&o));
}
