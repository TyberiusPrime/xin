//! Other machines through the `xin` binary: `xin key`, `xin push` (over a stand-in for ssh) and
//! `xin serve`, whose results another project uses.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};

use common::{XIN, project, text, xin};
use fs_err as fs;

/// Declare `remotes` in the graph in `dir`.
fn declare(dir: &Path, remotes: &str) {
    let json = fs::read_to_string(dir.join("xin.json")).unwrap();
    let head = r#"{"xin": 1, "#;
    assert!(json.starts_with(head));
    fs::write(
        dir.join("xin.json"),
        json.replacen(head, &format!(r#"{head}"remotes": [{remotes}], "#), 1),
    )
    .unwrap();
}

/// `xin serve`, killed at the end of the test, and its address.
struct Serving(Child, String);

impl Serving {
    fn start(store: &Path, key: &Path) -> Serving {
        let mut child = Command::new(XIN)
            .arg("serve")
            .arg(store)
            .args(["--listen", "127.0.0.1:0", "--threads", "2", "--key"])
            .arg(key)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let url = line
            .split_whitespace()
            .find(|w| w.starts_with("http://"))
            .unwrap_or_else(|| panic!("no address: {line}"))
            .to_owned();
        Serving(child, url)
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn keys_are_made_once_and_name_themselves() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let generate = || xin(dir, &["key", "generate", "lab-1", "--out", "secret"]);
    let o = generate();
    assert!(o.status.success(), "{}", text(&o));
    let public = String::from_utf8(o.stdout).unwrap();
    assert!(public.starts_with("lab-1:"), "{public}");
    let mode = fs::metadata(dir.join("secret"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0, "readable by its owner only");
    let o = xin(dir, &["key", "public", "secret"]);
    assert_eq!(String::from_utf8(o.stdout).unwrap(), public);
    let before = fs::read(dir.join("secret")).unwrap();
    assert!(!generate().status.success(), "never overwritten");
    assert_eq!(fs::read(dir.join("secret")).unwrap(), before);
}

#[test]
fn pushed_results_are_served_to_another_project() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    // A path the remote's shell has to see quoted.
    let lab = tmp.path().join("the lab's store");
    let o = xin(
        tmp.path(),
        &["store", "init", "--shared", lab.to_str().unwrap()],
    );
    assert!(o.status.success(), "{}", text(&o));
    // "ssh": drops the host and runs the command here, with this `xin` on its PATH.
    let ssh = tmp.path().join("ssh");
    fs::write(
        &ssh,
        format!(
            "#!/bin/sh\n[ \"$1\" = -q ] && [ \"$2\" = me@lab ] || exit 9\nPATH={}:$PATH exec sh -c \"$3\"\n",
            Path::new(XIN).parent().unwrap().display()
        ),
    )
    .unwrap();
    fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let push = |dir: &Path, args: &[&str]| -> Output {
        Command::new(XIN)
            .arg("push")
            .args(args)
            .current_dir(dir)
            .env("XIN_SSH", format!("{} -q", ssh.display()))
            .output()
            .unwrap()
    };
    let o = xin(tmp.path(), &["key", "generate", "lab", "--out", "secret"]);
    let public = String::from_utf8(o.stdout).unwrap().trim().to_owned();
    let serving = Serving::start(&lab, &tmp.path().join("secret"));
    let remote = format!(
        r#"{{"name": "lab", "url": "{}", "keys": ["{public}"], "ssh": "me@lab:{}"}}, {{"name": "web", "url": "{}", "keys": ["{public}"]}}"#,
        serving.1,
        lab.display(),
        serving.1
    );

    let one = tmp.path().join("one");
    fs::create_dir(&one).unwrap();
    let jobs = [
        ("a/x", "r1", "cat $in_r > f"),
        ("a/y", "r2", "cat $in_r > f"),
        ("b", "r1", "echo b > f"),
    ];
    project(&one, &jobs);
    declare(&one, &remote);
    // Before the first build there is nothing to push from.
    assert!(!push(&one, &["lab"]).status.success());
    let o = xin(&one, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    for (args, why) in [
        (&["nowhere"][..], "no remote \"nowhere\""),
        (&["web"], "remote web has no `ssh`"),
        (&["lab", "nope"], "nope: no result to push"),
        (&["lab", "nope/*"], "nope/*: matches no job with a result"),
    ] {
        let o = push(&one, args);
        assert!(
            !o.status.success() && text(&o).contains(why),
            "{args:?}: {}",
            text(&o)
        );
    }
    // A glob, and one of its jobs again: each is pushed once.
    let o = push(&one, &["lab", "a/*", "a/x"]);
    let t = text(&o);
    assert!(
        o.status.success() && t.contains("pushed 2 job(s) to lab: "),
        "{t}"
    );

    // Another project that never built them: a dry run says where they would come from.
    let two = tmp.path().join("two");
    fs::create_dir(&two).unwrap();
    project(&two, &jobs);
    declare(&two, &remote);
    let o = xin(&two, &["build", "-n"]);
    let t = text(&o);
    assert_eq!(o.status.code(), Some(2), "{t}");
    assert!(t.contains("download  a/x  from remote lab, "), "{t}");
    assert!(t.contains("    download 2 objects, "), "{t}");
    assert!(t.contains("run       b"), "{t}");
    let o = xin(&two, &["build"]);
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(
        t.lines()
            .any(|l| l.starts_with("cached    a/x  ")
                && l.ends_with("  (on remote lab, downloaded)")),
        "{t}"
    );
    assert!(
        t.lines()
            .any(|l| l.starts_with("downloaded 2 object(s), ") && l.ends_with(" from remote lab")),
        "{t}"
    );
    assert_eq!(fs::read(two.join("results/a/x/f")).unwrap(), b"one");
    assert_eq!(fs::read(two.join("results/a/y/f")).unwrap(), b"two");
    let o = xin(&two, &["job", "log", "a/x", "--list"]);
    assert!(text(&o).contains("no runs recorded"), "{}", text(&o));

    // A result that differs from the remote's: it says so, and fails.
    let three = tmp.path().join("three");
    fs::create_dir(&three).unwrap();
    let noise = [("noise", "r1", "head -c 8 /dev/urandom > f")];
    for (dir, ok) in [(&one, true), (&three, false)] {
        project(dir, &noise);
        // The second is not to see the first one's.
        declare(dir, &remote.replace(&serving.1, "http://127.0.0.1:9"));
        let o = xin(dir, &["build"]);
        let t = text(&o);
        assert!(o.status.success(), "{t}");
        assert!(
            t.contains("xin: remote lab was down: ")
                && t.contains("xin: decided without it (it may have had them): noise\n"),
            "{t}"
        );
        let o = push(dir, &["lab", "noise"]);
        assert_eq!(o.status.success(), ok, "{}", text(&o));
        assert_eq!(text(&o).contains("noise: CONFLICT: lab has"), !ok);
    }

    // What only led to a result that comes from the remote stays there.
    let chain = [
        ("mid", "r1", "echo mid > f"),
        ("top", "mid", "echo top > f"),
    ];
    let four = tmp.path().join("four");
    fs::create_dir(&four).unwrap();
    for dir in [&one, &four] {
        project(dir, &chain);
        declare(dir, &remote);
    }
    let o = xin(&one, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = push(&one, &["lab", "mid", "top"]);
    assert!(o.status.success(), "{}", text(&o));
    let t = text(&xin(&four, &["build"]));
    assert!(
        t.lines()
            .any(|l| l.starts_with("known     mid  ") && l.ends_with("  (on remote lab)")),
        "{t}"
    );
}
