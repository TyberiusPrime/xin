//! `xin store mv` through the `xin` binary (D-168): stores that need no build.

mod common;

use common::{text, xin};
use fs_err as fs;

/// A store moves to a new path; one that exists or is missing is refused. A project store
/// leaves a link behind at `.xin/store`, and moves back onto it.
#[test]
fn a_store_moves_and_a_project_store_leaves_a_link() {
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let ok = |args: &[&str]| {
        let o = xin(t, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    ok(&["store", "init", "lab"]);
    let id = |p: &str| fs::read_to_string(t.join(p).join("xin-store.json")).unwrap();
    let before = id("lab");
    let out = ok(&["store", "mv", "lab", "moved"]);
    assert!(out.contains("moved store"), "{out}");
    assert!(!t.join("lab").exists());
    assert_eq!(id("moved"), before);

    fs::create_dir(t.join("there")).unwrap();
    let o = xin(t, &["store", "mv", "moved", "there"]);
    assert!(
        !o.status.success() && text(&o).contains("there exists"),
        "{}",
        text(&o)
    );
    let o = xin(t, &["store", "mv", "nothing", "x"]);
    assert!(!o.status.success(), "{}", text(&o));

    // A project's store: away, with a link left behind, and back.
    let p = t.join("p");
    fs::create_dir_all(p.join(".xin")).unwrap();
    assert!(xin(&p, &["store", "init", ".xin/store"]).status.success());
    let away = t.join("disk/store");
    fs::create_dir(t.join("disk")).unwrap();
    let o = xin(&p, &["store", "mv", away.to_str().unwrap()]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        text(&o).contains(".xin/store is a link to it now"),
        "{}",
        text(&o)
    );
    let link = p.join(".xin/store");
    assert_eq!(
        fs::read_link(&link).unwrap(),
        fs::canonicalize(&away).unwrap()
    );
    assert!(xin(&p, &["snapshot", "list"]).status.success());

    let o = xin(&p, &["store", "mv", ".xin/store"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(fs::symlink_metadata(&link).unwrap().is_dir());
    assert!(!away.exists());
    assert!(xin(&p, &["snapshot", "list"]).status.success());
}
