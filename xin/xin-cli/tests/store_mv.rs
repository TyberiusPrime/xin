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

/// A project of a job `e` that writes `text`, and `j`, which uses it.
fn graph(p: &std::path::Path, text: &str) {
    common::project(p, &[]);
    fs::write(
        p.join("xin.json"),
        format!(
            r#"{{"xin": 1, "nodes": {{"base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
"e": {{"kind": "build", "drv": {{"base": "base", "script": "echo {text} > f"}}}},
"j": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"e": "e"}}, "script": "(echo of; cat $in_e/f) > f"}}}}}}}}"#
        ),
    )
    .unwrap();
}

/// What `xin store gc --before` takes: a time after every build so far.
fn cut() -> String {
    std::thread::sleep(std::time::Duration::from_millis(1100));
    jiff::Timestamp::now()
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// Result links keep what they lead to: in a project whose store was moved, too. A clone can't
/// tell where that project is, and collects nothing.
#[test]
fn a_collection_after_a_move_keeps_what_is_linked() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let p = &tmp.path().join("p");
    fs::create_dir(p).unwrap();
    let ok = |dir: &std::path::Path, args: &[&str]| {
        let o = xin(dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    graph(p, "one");
    ok(p, &["build"]);
    ok(p, &["store", "mv", "../big"]);
    // Newer builds, of something else: `results/` is still the first one's.
    graph(p, "two");
    ok(p, &["build", "e"]);
    let before = cut();
    graph(p, "three");
    ok(p, &["build", "e"]);
    let linked = || fs::read_to_string(p.join("results/j/f")).ok();
    assert_eq!(linked().as_deref(), Some("of\none\n"));

    let gc = ["store", "gc", "--trim", "--before", &before, "--yes"];
    let out = ok(p, &gc);
    assert_eq!(linked().as_deref(), Some("of\none\n"), "{out}");
    assert!(!out.contains("not a project store"), "{out}");

    ok(p, &["snapshot", "clone", "HEAD", "../clone"]);
    let o = xin(&tmp.path().join("clone"), &gc);
    assert_eq!(linked().as_deref(), Some("of\none\n"), "{}", text(&o));
    assert!(!o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("run it in the project"), "{}", text(&o));
}

/// A snapshot that a view in the project is named after stays, also when a clone prunes.
#[test]
fn a_clone_keeps_the_snapshots_the_project_looks_at() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let p = &tmp.path().join("p");
    fs::create_dir(p).unwrap();
    let ok = |dir: &std::path::Path, args: &[&str]| {
        let o = xin(dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    graph(p, "zero");
    ok(p, &["build"]);
    let clone = tmp.path().join("clone");
    ok(p, &["snapshot", "clone", "HEAD", "../clone"]);
    graph(p, "one");
    ok(p, &["build"]);

    // A view named after a snapshot keeps it.
    ok(p, &["snapshot", "link", "HEAD"]);
    let view = fs::read_dir(p)
        .unwrap()
        .map(|d| d.unwrap().file_name().into_string().unwrap())
        .find(|n| n.starts_with("results@"))
        .unwrap();
    let before = cut();
    graph(p, "two");
    ok(p, &["build"]);
    ok(
        &clone,
        &["store", "gc", "--prune", "--before", &before, "--yes"],
    );
    let snap = view.strip_prefix("results@").unwrap();
    let list = ok(p, &["snapshot", "list"]);
    assert!(list.contains(snap), "{snap} in {list}");
}

/// Result links lead into the store a job is placed in. When its copy there goes, they follow
/// the result to its new store, in the project and in its clones.
#[test]
fn result_links_follow_a_result_to_its_new_store() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let p = &tmp.path().join("p");
    fs::create_dir(p).unwrap();
    let ok = |dir: &std::path::Path, args: &[&str]| {
        let o = xin(dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    let place = |meta: &str| {
        common::project(p, &[]);
        fs::write(
            p.join("xin.json"),
            format!(
                r#"{{"xin": 1, "stores": [{{"name": "lab", "path": "../lab"}}, {{"name": "lab2", "path": "../lab2"}}],
"nodes": {{"base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
"j": {{"kind": "build", "drv": {{"base": "base", "script": "echo one > f"}}, "meta": {{{meta}}}}}}}}}"#
            ),
        )
        .unwrap();
    };
    ok(p, &["store", "init", "../lab"]);
    ok(p, &["store", "init", "../lab2"]);
    place(r#""store": "lab""#);
    ok(p, &["build"]);
    ok(p, &["snapshot", "clone", "HEAD", "../clone"]);
    let clone = tmp.path().join("clone");
    // Where the link to `j` leads: the store's directory.
    let leads_to = |dir: &std::path::Path, out: &str| {
        let f = dir.join("results/j/f");
        assert_eq!(
            fs::read_to_string(&f).ok().as_deref(),
            Some("one\n"),
            "{out}"
        );
        let at = fs::canonicalize(&f).unwrap();
        let rel = at
            .strip_prefix(fs::canonicalize(tmp.path()).unwrap())
            .unwrap();
        rel.iter().next().unwrap().to_str().unwrap().to_owned()
    };
    assert_eq!(leads_to(p, "built"), "lab");
    assert_eq!(leads_to(&clone, "cloned"), "lab");

    for (meta, store) in [(r#""store": "lab2""#, "lab2"), ("", "p")] {
        place(meta);
        let out = ok(p, &["store", "locations", "makeitso", "--remove"]);
        assert!(out.contains("1 object(s) (4 B) from lab"), "{out}");
        assert_eq!(leads_to(p, &out), store, "{out}");
        assert_eq!(leads_to(&clone, &out), store, "{out}");
    }
}

/// A store that moves again: a clone's link leads straight to it, and is pointed at the new
/// place, and so are its result links. A clone whose link leads elsewhere stays as it is.
#[test]
fn a_clone_follows_a_store_that_moves_again() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let p = &t.join("p");
    fs::create_dir(p).unwrap();
    let ok = |dir: &std::path::Path, args: &[&str]| {
        let o = xin(dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    graph(p, "one");
    ok(p, &["build"]);
    ok(p, &["store", "mv", "../big"]);
    for c in ["clone", "other", "gone"] {
        ok(p, &["snapshot", "clone", "HEAD", &format!("../{c}")]);
    }
    let link = |c: &str| t.join(c).join(".xin/store");
    fs::remove_file(link("other")).unwrap();
    fs_err::os::unix::fs::symlink("../../nowhere", link("other")).unwrap();
    fs::remove_dir_all(t.join("gone")).unwrap();

    let out = ok(p, &["store", "mv", "../bigger"]);
    assert_eq!(
        out.matches("the clone's store link leads to the new place")
            .count(),
        1,
        "{out}"
    );
    assert!(!out.contains("still to do"), "{out}");
    let new = fs::canonicalize(t.join("bigger")).unwrap();
    for c in ["p", "clone"] {
        assert_eq!(fs::canonicalize(link(c)).unwrap(), new, "{c}: {out}");
        let f = t.join(c).join("results/j/f");
        assert_eq!(fs::read_to_string(&f).unwrap(), "of\none\n", "{c}: {out}");
    }
    assert_eq!(
        fs::read_link(link("clone")).unwrap(),
        std::path::Path::new("../../bigger")
    );
    assert_eq!(
        fs::read_link(link("other")).unwrap(),
        std::path::Path::new("../../nowhere")
    );
    ok(&t.join("clone"), &["build"]);
}
