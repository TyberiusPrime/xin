//! `xin lock adopt` (D-159) through the `xin` binary: data taken as a netbuild's output, used
//! by the next build without running the netbuild, with what used the old output built again.
//!
//! Needs bubblewrap, a delegated cgroup scope and `XIN_BOOTSTRAP` (a static busybox), as the
//! sandbox tests do: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not available.

mod common;

use std::path::Path;

use common::{project, text, xin};
use fs_err as fs;

/// A project with a netbuild `net` that gives other bytes on every run (a source that can't
/// give the same download again), a job `use` that reads it, and a build job `job`.
fn netbuild_project(dir: &Path, oh: Option<&str>) {
    project(dir, &[("job", "r1", "cat $in_r > f")]);
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let pinned = oh.map_or_else(String::new, |oh| format!(r#", "oh": "{oh}""#));
    let more = format!(
        r#""net": {{"kind": "netbuild", "drv": {{"base": "base", "script": "head -c 8 /dev/urandom > noise"{pinned}}}}},
"use": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"n": "net"}}, "script": "cat $in_n/noise > f"}}}},
"#
    );
    let graph = graph.replacen(r#""base": {"#, &format!(r#"{more}"base": {{"#), 1);
    fs::write(dir.join("xin.json"), graph).unwrap();
}

/// The `oh_…` after `prefix` in `out`.
fn oh_after(out: &str, prefix: &str) -> String {
    let at = out
        .find(prefix)
        .unwrap_or_else(|| panic!("{prefix} in {out}"))
        + prefix.len();
    out[at..].chars().take(67).collect()
}

#[test]
fn adopted_data_replaces_a_netbuilds_pin() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    netbuild_project(dir, None);
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["lock", "show", "net"]);
    let damaged = oh_after(&text(&o), r#""oh": ""#);
    assert!(damaged.starts_with("oh_"), "{}", text(&o));

    // The repaired data, as the netbuild would have made it.
    let fixed = tmp.path().join("fixed");
    fs::create_dir(&fixed).unwrap();
    fs::write(fixed.join("noise"), "repaired\n").unwrap();
    let o = xin(dir, &["lock", "adopt", "net", fixed.to_str().unwrap()]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let adopted = oh_after(&out, "net: pinned ");
    assert_ne!(adopted, damaged);
    assert!(
        out.contains(&format!(
            "(was {damaged}) in xin.lock, copied into the store"
        )),
        "{out}"
    );
    assert!(out.contains(&format!("oh=\"{adopted}\"")), "{out}");
    assert!(out.contains("xin store forget oh_"), "{out}");
    let o = xin(dir, &["lock", "show", "net"]);
    let pins = text(&o);
    assert!(
        pins.contains(&adopted) && !pins.contains(&damaged),
        "{pins}"
    );

    // The next build finds the result: the netbuild doesn't run (it would give other bytes
    // than the pin, and fail), what read the old output builds again.
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("cached    net"), "{out}");
    assert_eq!(
        fs::read_to_string(dir.join("results/use/f")).unwrap(),
        "repaired\n"
    );
    // Its runs say where the data came from.
    let o = xin(dir, &["job", "log", "net"]);
    let out = text(&o);
    assert!(
        out.contains(&format!("adopted ({})", fixed.display())),
        "{out}"
    );

    // Again: nothing to do.
    let o = xin(dir, &["lock", "adopt", "net", fixed.to_str().unwrap()]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains(&format!("net: already pinned to {adopted}: nothing to do")),
        "{out}"
    );

    // A netbuild's output is a directory: a file is refused, and nothing changes.
    let o = xin(
        dir,
        &[
            "lock",
            "adopt",
            "net",
            fixed.join("noise").to_str().unwrap(),
        ],
    );
    assert!(!o.status.success());
    assert!(
        text(&o).contains("not a directory: a netbuild's output is a directory"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["lock", "show", "net"]);
    assert!(text(&o).contains(&adopted), "{}", text(&o));

    // Again: it is the pin already.
    let o = xin(dir, &["lock", "adopt", "net", fixed.to_str().unwrap()]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("already pinned to") && out.contains("nothing to do"),
        "{out}"
    );

    // Only netbuilds.
    let o = xin(dir, &["lock", "adopt", "job", fixed.to_str().unwrap()]);
    assert!(!o.status.success());
    assert!(text(&o).contains("job is not a netbuild"), "{}", text(&o));
    let o = xin(dir, &["lock", "adopt", "nett", fixed.to_str().unwrap()]);
    assert!(!o.status.success());
    assert!(
        text(&o).contains("nett is not a job of the graph"),
        "{}",
        text(&o)
    );
}

/// A netbuild the program pins (`oh=`): the result is there, the program has to name it.
#[test]
fn a_netbuild_the_program_pins_is_told_its_new_oh() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    netbuild_project(dir, None);
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["lock", "show", "net"]);
    let damaged = oh_after(&text(&o), r#""oh": ""#);
    netbuild_project(dir, Some(&damaged));
    fs::remove_file(dir.join("xin.lock")).unwrap();

    let fixed = tmp.path().join("fixed");
    fs::create_dir(&fixed).unwrap();
    fs::write(fixed.join("noise"), "repaired\n").unwrap();
    let o = xin(dir, &["lock", "adopt", "net", fixed.to_str().unwrap()]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let adopted = oh_after(&out, "net: adopted ");
    assert!(out.contains(&format!("(was {damaged})")), "{out}");
    assert!(
        out.contains(&format!("set oh=\"{adopted}\" there")),
        "{out}"
    );
    assert!(!dir.join("xin.lock").exists());

    netbuild_project(dir, Some(&adopted));
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("cached    net"), "{out}");
    assert_eq!(
        fs::read_to_string(dir.join("results/use/f")).unwrap(),
        "repaired\n"
    );
}

/// A project with two fetches of one URL (one pin, used by both) and one of another.
fn fetch_project(dir: &Path) {
    fs::write(dir.join("shared.txt"), "shared").unwrap();
    fs::write(dir.join("other.txt"), "other").unwrap();
    let fetch = |id: &str, file: &str| {
        format!(
            r#""{id}": {{"kind": "fetch", "drv": {{"url": "file://{}"}}}}"#,
            dir.join(file).display()
        )
    };
    let nodes = [
        fetch("one", "shared.txt"),
        fetch("two", "shared.txt"),
        fetch("three", "other.txt"),
    ];
    fs::write(
        dir.join("xin.json"),
        format!(r#"{{"xin": 1, "nodes": {{{}}}}}"#, nodes.join(",\n")),
    )
    .unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
}

/// Jobs that use the same pin can be named together: forgetting it for the first is what was
/// asked for the second too. What a wrong name is close to is said, whatever came before it.
#[test]
fn jobs_that_share_a_pin_are_updated_together() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fetch_project(dir);
    let o = xin(dir, &["lock", "update", "one", "two", "one"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert_eq!(out, "removed 1 pin(s); the next build pins again\n");
    let left = text(&xin(dir, &["lock", "list"]));
    assert!(
        left.contains("# used by three, pinned ") && !left.contains("shared.txt"),
        "{left}"
    );

    let o = xin(dir, &["lock", "update", "three", "thre"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(
        out.contains("no pin is used by thre") && out.contains("three?"),
        "{out}"
    );
    assert!(out.contains("removed 1 pin(s)"), "{out}");
}

/// What the lock commands print, and what they say when there is nothing.
#[test]
fn pins_listed_shown_and_forgotten() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let o = xin(dir, &["lock", "list"]);
    assert!(
        !o.status.success() && text(&o).contains("xin.lock: no lock file here"),
        "{}",
        text(&o)
    );
    fetch_project(dir);
    let list = text(&xin(dir, &["lock", "list"]));
    assert!(
        list.contains("# used by one, two, pinned ") && list.contains("# used by three, pinned "),
        "{list}"
    );
    let show = text(&xin(dir, &["lock", "show", "two"]));
    assert!(
        show.contains("shared.txt") && !show.contains("other.txt"),
        "{show}"
    );
    let o = xin(dir, &["lock", "show", "thre"]);
    let out = text(&o);
    assert!(
        !o.status.success()
            && out.contains("no pin is used by thre")
            && out.contains("did you mean: three?"),
        "{out}"
    );
    let o = xin(dir, &["lock", "update", "nothing-like-it"]);
    assert!(!o.status.success());
    assert_eq!(text(&o), "xin: no pin is used by nothing-like-it\n");
    for want in [
        "removed 2 pin(s); the next build pins again\n",
        "no pins to remove\n",
    ] {
        let o = xin(dir, &["lock", "update", "--all"]);
        assert!(o.status.success(), "{}", text(&o));
        assert_eq!(text(&o), want);
    }
}

/// What `xin lock adopt` pins the data for: a netbuild that never worked, by the recipe its
/// last build tried, also when earlier recipes have pins; one pinned on another machine, by the
/// lock alone; one with two pins, by the pin its latest build used.
#[test]
fn adopting_finds_the_recipe() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    fs::create_dir(&dir).unwrap();
    let data = |name: &str| {
        let d = tmp.path().join(name);
        fs::create_dir(&d).unwrap();
        fs::write(d.join("noise"), name).unwrap();
        d.to_str().unwrap().to_owned()
    };
    let adopt = |path: &str| {
        let o = xin(&dir, &["lock", "adopt", "net", path]);
        assert!(o.status.success(), "{}", text(&o));
        text(&o)
    };
    let used = || {
        let o = xin(&dir, &["build"]);
        assert!(o.status.success(), "{}", text(&o));
        fs::read_to_string(dir.join("results/use/f")).unwrap()
    };
    let graph = |script: &str| {
        netbuild_project(&dir, None);
        let g = fs::read_to_string(dir.join("xin.json")).unwrap();
        let g = g.replacen("head -c 8 /dev/urandom > noise", script, 1);
        fs::write(dir.join("xin.json"), g).unwrap();
    };
    let one = data("one");
    // Only the job that has nothing to do with it: that makes the store.
    let other = || {
        let o = xin(&dir, &["build", "job"]);
        assert!(o.status.success(), "{}", text(&o));
    };
    graph("exit 1");
    other();
    let o = xin(&dir, &["lock", "adopt", "net", &one]);
    assert!(
        !o.status.success() && text(&o).contains("no build of it in the history"),
        "{}",
        text(&o)
    );
    assert!(!xin(&dir, &["build"]).status.success());
    let out = adopt(&one);
    assert!(
        out.contains("net: pinned oh_") && !out.contains("(was ") && !out.contains("forget"),
        "{out}"
    );
    assert_eq!(used(), "one");

    // Another machine: the lock, and an empty store.
    fs::rename(dir.join(".xin"), tmp.path().join("old")).unwrap();
    other();
    let out = adopt(&one);
    assert!(
        out.contains(" (already its pin) in xin.lock, ") && !out.contains("forget"),
        "{out}"
    );
    assert_eq!(used(), "one");

    // Another recipe, and its own pin.
    graph("echo made > noise");
    assert_eq!(used(), "made\n");
    let out = adopt(&data("two"));
    assert!(out.contains("(was oh_"), "{out}");
    assert_eq!(used(), "two");
    graph("exit 1");
    assert_eq!(used(), "one");

    // A recipe that fails, with the others' pins still in the lock: it gets the data, and
    // theirs stay.
    graph("exit 2");
    assert!(!xin(&dir, &["build"]).status.success());
    let out = adopt(&data("three"));
    assert!(!out.contains("(was "), "{out}");
    assert_eq!(used(), "three");
    graph("exit 1");
    assert_eq!(used(), "one");
}

/// D-197: the graph may have moved on since a job waited: adopted for by the hash its line gave,
/// the result is that of the recipe it was made for, in the lock of the project it is of.
#[test]
fn a_result_is_adopted_for_a_recipe_hash() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let sub = dir.join("sub");
    fs::create_dir_all(sub.join("base")).unwrap();
    fs::write(sub.join("base/b"), "b").unwrap();
    fs::create_dir_all(dir.join("made")).unwrap();
    fs::write(dir.join("made/hits.tsv"), "hit").unwrap();
    let write = |script: &str| {
        let text = format!(
            "import xin\n\nxin.impure(\"hits\", base=xin.ingest(\"base\"), script=\"{script}\", export=True)\n"
        );
        fs::write(sub.join("xinfile.py"), text).unwrap();
    };
    write("one");
    fs::write(
        dir.join("xinfile.py"),
        "import xin\n\nxin.nest(\"s\", \"sub\", export=True)\n",
    )
    .unwrap();

    let adopt = |args: &[&str]| {
        let o = xin(dir, &[&["lock", "adopt"], args].concat());
        (o.status.success(), text(&o))
    };
    // The hash its `waiting` line gives.
    let waits = || {
        let o = xin(dir, &["build"]);
        let out = text(&o);
        assert_eq!(o.status.code(), Some(3), "{out}");
        let (_, rest) = out.split_once("(ih_").expect(&out);
        rest.split_once(')').expect(&out).0.to_owned()
    };
    let one = waits();
    write("two");
    let two = waits();
    assert_ne!(one, two);
    for (what, why) in [
        ("ih_00000000", "has this hash in the store"),
        ("ih_12", "at least 4"),
        ("ih_wxyz", "not a hash"),
    ] {
        let (ok, out) = adopt(&[what, "made"]);
        assert!(!ok && out.contains(why), "{out}");
    }
    let (ok, out) = adopt(&[&format!("ih_{two}"), "made"]);
    assert!(ok, "{out}");
    let oh = oh_after(&out, "pinned ");
    let pins = fs::read_to_string(sub.join("xin.lock")).unwrap();
    assert!(pins.contains(&oh), "{pins}");
    let o = xin(dir, &["build"]);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o));

    write("one");
    assert_eq!(waits(), one);
    write("two");
    assert_eq!(xin(dir, &["build"]).status.code(), Some(0));
    // The result's own hash is no recipe's.
    let shown = text(&xin(dir, &["job", "show", "s/hits"]));
    let result = shown.lines().find_map(|l| l.strip_prefix("ih ")).unwrap();
    let (ok, out) = adopt(&[result.trim(), "made"]);
    assert!(!ok && out.contains("without a result"), "{out}");
    assert!(shown.contains(oh.trim_start_matches("oh_")), "{shown}");
}
