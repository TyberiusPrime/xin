//! What `xin build` says as it goes and at the end, and what it removes, through the `xin`
//! binary.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{XIN, project, text, xin};
use fs_err as fs;

fn sandbox_tests() -> bool {
    std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_none()
}

/// Many jobs behind one: at most 20 lines each say what a view left out and what an
/// interrupted build didn't get to.
#[test]
fn long_lists_are_cut() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let names: Vec<String> = (1..=22).map(|i| format!("t{i:02}")).collect();
    let graph = |first: &str, n: usize| {
        let mut jobs = vec![("first", "r1", first), ("ok", "r1", "echo ok > f")];
        jobs.extend(names[..n].iter().map(|t| (t.as_str(), "first", "echo > f")));
        project(dir, &jobs);
    };
    // 22 left out: two more than are shown.
    graph("exit 3", 22);
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(
        out.contains("results-partial/: 1 of 23 entries; left out:"),
        "{out}"
    );
    assert!(out.contains("\n      t20: "), "{out}");
    assert!(!out.contains("\n      t21: "), "{out}");
    assert!(
        out.contains("\n      … and 2 more (xin snapshot show)"),
        "{out}"
    );
    // 20: all shown, nothing more.
    graph("exit 3", 20);
    let out = text(&xin(dir, &["build"]));
    assert!(out.contains("\n      t20: "), "{out}");
    assert!(!out.contains(" more ("), "{out}");
    // `-q` shows what went wrong, without what was there before.
    let out = text(&xin(dir, &["build", "-q"]));
    assert!(
        out.contains("FAILED") && !out.contains("ingested") && !out.contains("cached"),
        "{out}"
    );

    // Interrupted while `first` runs: it was running, the others weren't started.
    for (n, more) in [(22, Some("… and 3 more (xin snapshot show ")), (19, None)] {
        graph(&format!("echo {n} > started; sleep 60"), n);
        let out = interrupted_build(dir);
        assert!(
            out.contains(&format!(
                "--- interrupted: 3 of {} node(s) done, 0 failed, {} not done; snapshot ",
                n + 4,
                n + 1
            )),
            "{out}"
        );
        assert!(
            out.contains("\n    first  (was running: cancelled)\n    t01  (not started)"),
            "{out}"
        );
        assert!(out.contains("\n    t19  (not started)"), "{out}");
        assert!(!out.contains("    t20  (not started)"), "{out}");
        // Not twice: a cancelled job isn't one that hadn't started.
        assert!(!out.contains("first  (not started)"), "{out}");
        match more {
            Some(m) => assert!(out.contains(m), "{out}"),
            None => assert!(!out.contains(" more"), "{out}"),
        }
    }
}

/// `xin build`, stopped by Ctrl-C once a job runs. Its output.
fn interrupted_build(dir: &std::path::Path) -> String {
    let log = dir.join("out.log");
    let to = fs::File::create(&log).unwrap().into_parts().0;
    let mut child = Command::new(XIN)
        .args(["build"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(to.try_clone().unwrap())
        .stderr(to)
        .spawn()
        .unwrap();
    let running = || {
        let jobs = dir.join(".xin/store/tmp");
        let mut todo = vec![jobs];
        while let Some(d) = todo.pop() {
            for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
                if e.file_name() == "started" {
                    return true;
                }
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    todo.push(e.path());
                }
            }
        }
        false
    };
    let start = Instant::now();
    while !running() {
        assert!(
            start.elapsed() < Duration::from_secs(30) && child.try_wait().unwrap().is_none(),
            "the job didn't start:\n{}",
            fs::read_to_string(&log).unwrap()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = child.id().to_string();
    Command::new("kill").args(["-INT", &pid]).status().unwrap();
    let status = child.wait().unwrap();
    let out = fs::read_to_string(&log).unwrap();
    assert_eq!(status.code(), Some(130), "{out}");
    out
}

/// A job that ran again says which of its outputs came out as before.
#[test]
fn outputs_that_stay_the_same_are_named() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let head = graph.strip_suffix("}}").unwrap();
    let build = |a: &str, b: &str, note: &str| {
        // `note`: another recipe, whatever the outputs are.
        fs::write(
            dir.join("xin.json"),
            format!(
                r#"{head},
"j": {{"kind": "build", "drv": {{"base": "base", "outputs": ["a", "b"], "script": "echo {a} > $out_a/f; echo {b} > $out_b/f # {note}"}}}}}}}}"#
            ),
        )
        .unwrap();
        let o = xin(dir, &["build"]);
        let out = text(&o);
        assert!(o.status.success(), "{out}");
        out.lines()
            .find(|l| l.starts_with("built     j"))
            .unwrap_or_else(|| panic!("{out}"))
            .to_owned()
    };
    assert!(!build("1", "1", "first").contains("before"));
    let l = build("1", "1", "second");
    assert!(l.contains("(same outputs as before)"), "{l}");
    let l = build("1", "2", "third");
    assert!(l.contains("(same as before: a)"), "{l}");
    let l = build("3", "3", "fourth");
    assert!(!l.contains("before"), "{l}");
}

/// D-151: a build removes an ephemeral job's output once its users are done, but only that: an
/// ephemeral output that a result link points to stays, and so does everything else.
#[test]
fn only_spent_ephemeral_outputs_are_removed() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let head = graph.strip_suffix("}}").unwrap();
    let write = |script: &str, exports: &str| {
        fs::write(
            dir.join("xin.json"),
            format!(
                r#"{head},
"mid": {{"kind": "build", "drv": {{"base": "base", "script": "seq 1 {script} > big"}}, "meta": {{"ephemeral": true}}}},
"top": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "mid"}}, "script": "head -n 1 $in_r/big > f; echo {script} >> f"}}}}}}{exports}}}"#
            ),
        )
        .unwrap();
    };
    let present = |args: &[&str]| {
        let mut all = vec!["job", "show", "--json"];
        all.extend(args);
        let o = xin(dir, &all);
        assert!(o.status.success(), "{}", text(&o));
        String::from_utf8_lossy(&o.stdout).contains("\"present\": true")
    };
    // A view that holds `mid` itself: its link keeps the output.
    write(
        "2000",
        r#", "exports": {"mids": {"mid": ["out"]}, "default": {"top": ["out"]}}"#,
    );
    let o = xin(dir, &["build", "mids"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(dir.join("results-mids/mid/big").exists());
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(!out.contains("removed the outputs"), "{out}");
    assert!(dir.join("results-mids/mid/big").exists());
    assert!(present(&["mid"]));

    // Without the link it goes, and nothing else does: not even an object that nothing
    // refers to, which is for `xin store gc`.
    fs::remove_dir_all(dir.join("results-mids")).unwrap();
    let extra = dir.join("extra.txt");
    fs::write(&extra, "nothing refers to this\n").unwrap();
    let store = xin_store::Store::open(&dir.join(".xin/store"), None).unwrap();
    let (loose, _) = store.ingest(&extra).unwrap();
    drop(store);
    write("2001", "");
    let out = text(&xin(dir, &["build"]));
    assert!(
        out.contains("removed the outputs of ephemeral mid ("),
        "{out}"
    );
    assert!(!present(&["mid"]) && present(&["top"]));
    let store = xin_store::Store::open(&dir.join(".xin/store"), None).unwrap();
    assert!(store.has_object(&loose));
    drop(store);

    // Only a result link keeps it, no snapshot: it comes from a build that failed after it.
    write(
        "1998",
        r#", "exports": {"mids": {"mid": ["out"]}, "default": {"top": ["out"]}}"#,
    );
    assert!(xin(dir, &["build", "mids"]).status.success());
    write("3000", "");
    let good = fs::read_to_string(dir.join("xin.json")).unwrap();
    fs::write(
        dir.join("xin.json"),
        good.replace("echo 3000 >> f", "exit 1"),
    )
    .unwrap();
    assert!(!xin(dir, &["build"]).status.success());
    let shown = xin(dir, &["job", "show", "mid"]);
    let shown = text(&shown);
    let outputs = shown.lines().find(|l| l.starts_with("outputs "));
    let outputs = outputs.unwrap_or_else(|| panic!("{shown}"));
    let object = &outputs[outputs.find("/o/").unwrap()..];
    let link = dir.join("results-mids/mid");
    let old = fs::read_link(&link).unwrap();
    let store_part = old.to_str().unwrap().split("/o/").next().unwrap();
    fs::remove_file(&link).unwrap();
    fs_err::os::unix::fs::symlink(format!("{store_part}{object}"), &link).unwrap();
    assert!(link.join("big").exists(), "{object}");
    fs::write(dir.join("xin.json"), good).unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!text(&o).contains("removed the outputs"), "{}", text(&o));
    assert!(link.join("big").exists());

    // Another process uses the store: nothing is removed now, and that is no error.
    let store = xin_store::Store::open(&dir.join(".xin/store"), None).unwrap();
    write("2002", "");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(!out.contains("remove") && !out.contains("warning"), "{out}");
    assert!(present(&["mid"]));
    drop(store);
}

/// Each outcome of a build line has its colour (D-77, D-172), as a job's state in a snapshot
/// has; the hashes are dim; and without colour the text is the same.
#[test]
fn outcomes_have_their_colours() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("ok", "r1", "echo ok > f"),
            ("bad", "r1", "exit 1"),
            ("after", "bad", "echo > f"),
            ("lit", "text", "cat $in_r/t > f"),
        ],
    );
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let head = graph.strip_suffix("}}").unwrap();
    fs::write(
        dir.join("xin.json"),
        format!(r#"{head}, "text": {{"kind": "literal", "drv": {{"files": {{"t": "x"}}}}}}}}}}"#),
    )
    .unwrap();
    let coloured = |args: &[&str]| {
        let o = xin(dir, &[&["--color", "always"], args].concat());
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let (green, blue, red, yellow) = ("32", "34", "1;31", "1;33");
    let out = coloured(&["build"]);
    for (outcome, sgr) in [
        ("built", green),
        ("ingested", blue),
        ("written", blue),
        ("FAILED", red),
        ("skipped", yellow),
    ] {
        let painted = format!("\x1b[{sgr}m{outcome}\x1b[0m");
        assert!(out.contains(&painted), "{outcome}: {out:?}");
        assert!(!out.contains(&format!("\n{outcome} ")), "{out:?}");
    }
    // Again: a cached job is dim.
    let out = coloured(&["build"]);
    assert!(
        out.contains("\x1b[2mcached\x1b[0m    ok  \x1b[2m"),
        "{out:?}"
    );
    // The states of the snapshot, and the labels of `xin job show`.
    let out = coloured(&["snapshot", "show", "HEAD~1"]);
    for (state, sgr) in [
        ("built", green),
        ("ingested", blue),
        ("written", blue),
        ("failed", red),
        ("skipped", yellow),
    ] {
        assert!(
            out.contains(&format!("\x1b[{sgr}m{state}\x1b[0m")),
            "{state}: {out:?}"
        );
    }
    let out = coloured(&["job", "show", "ok"]);
    assert!(
        out.starts_with("\x1b[2mjob\x1b[0m      \x1b[1mok\x1b[0m\n"),
        "{out:?}"
    );

    // A pipe has none, unless forced; NO_COLOR wins over that, `0` is not set.
    let with = |vars: &[(&str, &str)]| {
        let o = Command::new(XIN)
            .args(["job", "show", "ok"])
            .envs(vars.iter().copied())
            .current_dir(dir)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).contains('\x1b')
    };
    assert!(!with(&[]));
    assert!(with(&[("CLICOLOR_FORCE", "1")]));
    assert!(!with(&[("CLICOLOR_FORCE", "0")]) && !with(&[("CLICOLOR_FORCE", "")]));
    assert!(!with(&[("CLICOLOR_FORCE", "1"), ("NO_COLOR", "1")]));
    assert!(with(&[("CLICOLOR_FORCE", "1"), ("NO_COLOR", "0")]));
}

/// How a build with failures ends: each count, and of each failure what there is to say.
#[test]
fn failures_are_counted_and_explained() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("silent", "r1", "exit 3"),
            ("loud", "r1", "echo out; echo err >&2; exit 4"),
            ("after", "silent", "echo > f"),
            ("more", "after", "echo > f"),
            ("third", "loud", "echo > f"),
            ("fine", "r1", "echo > f"),
        ],
    );
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    let end = out
        .lines()
        .find(|l| l.starts_with("--- graph done: "))
        .unwrap();
    assert!(
        end.starts_with("--- graph done: ✘ 8 nodes (2 failed, 3 skipped) in "),
        "{end}"
    );
    // The time of day is for `xin watch`.
    assert!(!end.contains(" at "), "{end}");
    // A job's block: its lines up to the next thing said.
    let block = |out: &str, head: &str| -> String {
        let at = out.find(head).unwrap_or_else(|| panic!("{head}: {out}"));
        let lines = out[at..].lines().enumerate();
        lines
            .take_while(|(i, l)| *i == 0 || l.starts_with(' '))
            .map(|(_, l)| format!("{}\n", l.trim()))
            .collect()
    };
    let silent = block(&out, "FAILED    silent (ih_");
    assert!(
        silent.contains("\nexit code 3\n")
            && silent.contains("\nstderr: (empty)\n")
            && silent.contains("\nstdout: (empty)\n")
            && silent.contains("\ntime-till-failure: "),
        "{silent}"
    );
    let loud = block(&out, "FAILED    loud (ih_");
    assert!(
        loud.contains("\nstderr: all 1 line(s)\n│ err\n") && loud.contains("\nstdout: 1 line(s): "),
        "{loud}"
    );

    // Nothing ran for it: nothing to look at.
    fs::remove_file(dir.join("r1")).unwrap();
    let out = text(&xin(dir, &["build"]));
    let r1 = block(&out, "FAILED    r1\n");
    for what in ["time-till-failure", "stderr", "stdout", "logs", "xin job"] {
        assert!(!r1.contains(what), "{r1}");
    }

    // Interrupted: what failed until then is counted.
    project(
        dir,
        &[
            ("silent", "r1", "exit 5"),
            ("slow", "r2", "sleep 1; echo > started; sleep 60"),
            ("after", "slow", "echo > f"),
        ],
    );
    let out = interrupted_build(dir);
    assert!(
        out.contains("--- interrupted: 4 of 6 node(s) done, 1 failed, 2 not done; "),
        "{out}"
    );
}

/// The graph is looked for here, or where `--file` says, and its paths are from there.
#[test]
fn the_graph_file_says_where_the_project_is() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    fs::create_dir(&dir).unwrap();
    project(&dir, &[("j", "r1", "cat $in_r > f")]);
    let o = xin(tmp.path(), &["build"]);
    assert!(
        !o.status.success() && text(&o).contains("no graph program (`xinfile.py`)"),
        "{}",
        text(&o)
    );
    let o = xin(tmp.path(), &["build", "--file", "p/xin.json"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(fs::read(dir.join("results/j/f")).unwrap(), b"one");
    assert!(!tmp.path().join(".xin").exists());
    // Its result was removed: it says why it ran again, and that nothing changed.
    let o = xin(&dir, &["store", "forget", "j"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = text(&xin(&dir, &["build"]));
    let line = out.lines().find(|l| l.starts_with("built     j")).unwrap();
    assert!(
        line.ends_with("  (its outputs weren't here: same output as before)"),
        "{line}"
    );
}

/// A job that is skipped, or failed, says where the program declared it.
#[test]
fn a_skipped_job_says_where_it_is_declared() {
    if !sandbox_tests() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    fs::remove_file(dir.join("xin.json")).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        "import xin\n\
         sh = xin.with_base(xin.ingest(\"base\"))\n\
         bad = sh.build(\"bad\", script=t\"exit 3\")\n\
         use = sh.build(\"use\", script=t\"cat {bad} > f\")\n",
    )
    .unwrap();
    let out = text(&xin(dir, &["build"]));
    let line = out.lines().find(|l| l.starts_with("skipped ")).unwrap();
    assert!(
        line.contains("use (trace: xinfile.py:4): its input bad failed"),
        "{line}"
    );
}
