//! `xin store mv` through the `xin` binary (D-168): stores that need no build.

mod common;

use common::{text, xin};
use fs_err as fs;
use xin_store::Store;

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

/// D-168: result links into the moved store are repaired in a project without its `xin.json` too
/// (generated, and ignored by git: `git clean` removes it).
#[test]
fn result_links_follow_the_store_without_a_graph() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("p");
    fs::create_dir_all(p.join(".xin")).unwrap();
    let run = |args: &[&str]| {
        let o = xin(&p, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    run(&["store", "init", ".xin/store"]);
    fs::write(p.join("data"), "x").unwrap();
    let store = Store::open(&p.join(".xin/store"), None).unwrap();
    let (oh, _) = store.ingest_from(&p.join("data"), &[]).unwrap();
    drop(store);
    run(&["store", "mv", "../first"]);
    fs::create_dir(p.join("results")).unwrap();
    let object = format!("o/{}", oh.digest.sharded_path());
    let link = p.join("results/data");
    fs::os::unix::fs::symlink(format!("../../first/{object}"), &link).unwrap();
    assert_eq!(fs::read(&link).unwrap(), b"x");

    let out = run(&["store", "mv", "../second"]);
    assert_eq!(fs::read(&link).unwrap(), b"x", "{out}");
    assert!(out.contains("repaired 1 result link(s)"), "{out}");
    // What can't be repaired is said.
    fs::remove_file(&link).unwrap();
    fs::os::unix::fs::symlink(format!("../../gone/o/00/{}", "00".repeat(32)), &link).unwrap();
    let out = run(&["store", "mv", "../third"]);
    assert!(
        out.contains("1 result link(s) still point nowhere") && out.contains("  results/data"),
        "{out}"
    );
}

/// D-168: moving a shared store repairs the projects of ours that use it, and says what is left
/// to do in each; `xin store roots`, `list` and `unroot` see it all along.
#[test]
fn a_shared_store_moves_and_its_projects_follow() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let t = fs::canonicalize(tmp.path()).unwrap();
    let (lab, moved, p) = (t.join("lab"), t.join("disk/lab"), t.join("p"));
    let (lab_s, moved_s) = (lab.to_str().unwrap(), moved.to_str().unwrap());
    fs::create_dir(t.join("disk")).unwrap();
    fs::create_dir(&p).unwrap();
    let ok = |dir: &std::path::Path, args: &[&str]| {
        let o = xin(dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    ok(&t, &["store", "init", "--shared", lab_s]);
    assert!(ok(&t, &["store", "roots", "--store", lab_s]).contains("no project roots"));
    common::project(&p, &[("x", "r1", "cat $in_r > f")]);
    let placed = |at: &str| {
        let json = fs::read_to_string(p.join("xin.json")).unwrap();
        let json = json.replacen(
            r#"{"xin": 1, "#,
            &format!(r#"{{"xin": 1, "stores": [{{"name": "lab", "path": "{at}"}}], "#),
            1,
        );
        json.replacen(
            r#""script": "cat $in_r > f"}"#,
            r#""script": "cat $in_r > f"}, "meta": {"store": "lab"}"#,
            1,
        )
    };
    let graph = placed(lab_s);
    fs::write(p.join("xin.json"), &graph).unwrap();
    ok(&p, &["build"]);
    let result = p.join("results/x/f");
    assert!(
        fs::canonicalize(&result).unwrap().starts_with(&lab),
        "placed in lab"
    );
    assert!(ok(&p, &["store", "list"]).contains(&format!("{lab_s}  (shared)")));
    let roots = ok(&t, &["store", "roots", "--store", lab_s]);
    assert!(
        roots.contains(p.to_str().unwrap()) && !roots.contains("STALE"),
        "{roots}"
    );

    let out = ok(&t, &["store", "mv", lab_s, moved_s]);
    assert!(
        out.contains("moved store ") && out.contains("still to do:"),
        "{out}"
    );
    assert!(
        out.contains(&format!("{}: pointed ", p.display()))
            && out.contains("1 result link(s) at its new place"),
        "{out}"
    );
    assert!(
        out.contains(&format!("in its xin.project.store(…) to {moved_s}")),
        "{out}"
    );
    // The result reads again before the graph is changed, from the new place.
    assert_eq!(fs::read(&result).unwrap(), b"one");
    assert!(fs::canonicalize(&result).unwrap().starts_with(&moved));
    assert!(ok(&p, &["store", "list"]).contains("(unavailable: "));
    fs::write(p.join("xin.json"), graph.replace(lab_s, moved_s)).unwrap();
    assert!(ok(&p, &["build"]).contains("cached    x"));

    let unroot = |id: &str| xin(&t, &["store", "unroot", "--store", moved_s, id]);
    let o = unroot("nobody");
    assert!(
        !o.status.success() && text(&o).contains("no project root matches"),
        "{}",
        text(&o)
    );
    let id = roots.split_whitespace().next().unwrap();
    let o = unroot(&id[..8]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(ok(&t, &["store", "roots", "--store", moved_s]).contains("no project roots"));
}
