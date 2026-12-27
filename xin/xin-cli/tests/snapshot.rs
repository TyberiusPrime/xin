//! `xin snapshot diff` through the `xin` binary.
//!
//! Needs bubblewrap, a delegated cgroup scope and `XIN_BOOTSTRAP` (a static busybox), as the
//! sandbox tests do: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not available.

mod common;

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{XIN, project, text, xin};
use fs_err as fs;

#[test]
fn a_renamed_job_is_one_line_in_a_diff() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("count", "r1", "cat $in_r > f"),
            ("gone", "r2", "cat $in_r > f"),
            // One recipe under two ids: renaming both can't be paired.
            ("twin/a", "r2", "cat $in_r $in_r > f"),
            ("twin/b", "r2", "cat $in_r $in_r > f"),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    project(
        dir,
        &[
            ("tally", "r1", "cat $in_r > f"),
            ("fresh", "r1", "cat $in_r $in_r $in_r > f"),
            ("pair/a", "r2", "cat $in_r $in_r > f"),
            ("pair/b", "r2", "cat $in_r $in_r > f"),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    let o = xin(dir, &["snapshot", "diff", "HEAD~1", "HEAD"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let lines: Vec<&str> = out.lines().collect();
    let has = |sign: &str, id: &str| {
        lines
            .iter()
            .any(|l| l.starts_with(sign) && l[2..].split_whitespace().next() == Some(id))
    };
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("~ tally") && l.contains("renamed from count")),
        "{out}"
    );
    assert!(!has("-", "count") && !has("+", "tally"), "{out}");
    assert!(has("-", "gone") && has("+", "fresh"), "{out}");
    for id in ["twin/a", "twin/b"] {
        assert!(has("-", id), "{out}");
    }
    for id in ["pair/a", "pair/b"] {
        assert!(has("+", id), "{out}");
    }
}

/// What the shell gets on a Tab: `xin` asked as fish asks it (`COMPLETE=fish xin -- <words>`).
fn complete(dir: &Path, words: &[&str]) -> Vec<String> {
    let o = Command::new(XIN)
        .env("COMPLETE", "fish")
        .arg("--")
        .arg("xin")
        .args(words)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn tab_completes_job_ids_and_snapshots_from_the_store() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("count", "r1", "cat $in_r > f"),
            ("qc/a", "r1", "cat $in_r $in_r > f"),
            ("qc/b", "r2", "cat $in_r > f"),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    // One level at a time, each job with its state in the latest build.
    let got = complete(dir, &["job", "log", ""]);
    assert!(got.contains(&"count\tbuilt".to_owned()), "{got:?}");
    assert!(got.contains(&"qc/\t2 jobs".to_owned()), "{got:?}");
    assert!(!got.iter().any(|l| l.starts_with("qc/a")), "{got:?}");
    assert_eq!(
        complete(dir, &["job", "log", "qc/"]),
        ["qc/a\tbuilt", "qc/b\tbuilt"]
    );
    // A job's outputs after a colon.
    assert_eq!(
        complete(dir, &["job", "log", "count:"]),
        ["count:out\toutput"]
    );
    // Snapshots: HEAD and the ones before it, with hash and time.
    let snaps = complete(dir, &["check", "--snapshot", "HEAD"]);
    assert!(
        snaps.first().is_some_and(|l| l.starts_with("HEAD\t")),
        "{snaps:?}"
    );
    // Asking leaves nothing behind in the store (no lease).
    assert_eq!(
        fs::read_dir(dir.join(".xin/store/roots/tmp"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn a_job_that_gives_the_same_output_again_says_so() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // `same` reads r1 but writes a constant, `copy` writes what r1 holds; `after` uses `same`.
    let jobs = [
        ("same", "r1", "cat $in_r > /dev/null; echo x > f"),
        ("copy", "r1", "cat $in_r > f"),
        ("after", "same", "cat $in_r/f > g"),
    ];
    project(dir, &jobs);
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    // The first time there is nothing to compare with.
    assert!(!out.contains("as before"), "{out}");

    fs::write(dir.join("r1"), "changed").unwrap();
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let line = |id: &str| {
        out.lines()
            .find(|l| l.split_whitespace().nth(1) == Some(id))
            .unwrap_or_else(|| panic!("no line for {id}:\n{out}"))
            .to_owned()
    };
    assert!(
        line("same").starts_with("built") && line("same").ends_with("(same output as before)"),
        "{out}"
    );
    assert!(
        line("copy").starts_with("built") && !line("copy").contains("as before"),
        "{out}"
    );
    assert!(line("after").starts_with("cached"), "{out}");
}

/// The execution records in a project's store.
fn records(dir: &Path) -> usize {
    fn count(p: &Path) -> usize {
        match fs::read_dir(p) {
            Ok(it) => it
                .flatten()
                .map(|e| {
                    if e.path().is_dir() {
                        count(&e.path())
                    } else {
                        1
                    }
                })
                .sum(),
            Err(_) => 0,
        }
    }
    count(&dir.join(".xin/store/x"))
}

/// The logs in a project's store, each a `.zst` file in a shard of `l/`.
fn logs(dir: &Path) -> usize {
    let Ok(shards) = fs::read_dir(dir.join(".xin/store/l")) else {
        return 0;
    };
    let files: Vec<_> = shards
        .flatten()
        .flat_map(|sh| fs::read_dir(sh.path()).unwrap().flatten())
        .map(|e| e.file_name())
        .collect();
    assert!(
        files.iter().all(|f| f.to_string_lossy().ends_with(".zst")),
        "{files:?}"
    );
    files.len()
}

#[test]
fn prune_forgets_snapshots_and_failed_runs_that_later_succeeded() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // 1: built; 2: fails (bookmarked); 3: a new version that works; 4: the same, cached.
    project(dir, &[("j", "r1", "echo one; cat $in_r > f")]);
    assert!(xin(dir, &["build"]).status.success());
    project(dir, &[("j", "r1", "echo two >&2; exit 1")]);
    assert!(!xin(dir, &["build"]).status.success());
    assert!(xin(dir, &["snapshot", "bookmark", "bad"]).status.success());
    project(dir, &[("j", "r1", "echo three; cat $in_r > g")]);
    assert!(xin(dir, &["build"]).status.success());
    assert!(xin(dir, &["build"]).status.success());
    assert_eq!(records(dir), 3);
    // "one", "two" (the failed run's stderr), "three", and the empty one they share.
    assert_eq!(logs(dir), 4);

    // The default keeps all of today, but the failed run has a later success.
    let o = xin(dir, &["store", "gc", "--prune"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("pruned:    0 of 4 snapshot(s) would be forgotten"),
        "{out}"
    );
    assert!(out.contains("dry run: nothing was deleted"), "{out}");
    assert!(out.contains("1 execution record(s) (1 of failed runs that later succeeded) and 0 recipe(s) would be removed"), "{out}");
    assert!(out.contains("logs:      1 would be removed"), "{out}");
    assert_eq!(records(dir), 3, "a dry run changes nothing");
    assert_eq!(logs(dir), 4, "a dry run changes nothing");

    // Everything before a date in the future: HEAD and the bookmark stay.
    let o = xin(
        dir,
        &["store", "gc", "--prune", "--before", "2099-01-01", "--yes"],
    );
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("pruned:    2 of 4 snapshot(s) forgotten"),
        "{out}"
    );
    assert!(!out.contains("dry run"), "{out}");
    assert!(out.contains("records:   1 execution record(s)"), "{out}");
    // Version 1's result is still in the store, so its record stays; the failed one goes.
    assert_eq!(records(dir), 2);
    // The failed run's log goes with its record.
    assert!(out.contains("logs:      1 removed (13 B)"), "{out}");
    assert_eq!(logs(dir), 3);
    let o = xin(dir, &["snapshot", "list"]);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr),
    );
    assert_eq!(
        stdout.lines().count(),
        3,
        "a header and two snapshots: {stdout}"
    );
    assert_eq!(
        stderr.matches("1 snapshot pruned on ").count(),
        2,
        "a marker per gap: {stderr}"
    );
    // HEAD~1 is the bookmark now, and the job's log still works.
    let o = xin(dir, &["snapshot", "show", "HEAD~1"]);
    assert!(text(&o).contains("bad"), "{}", text(&o));
    let o = xin(dir, &["job", "log", "j", "--stdout"]);
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        "three\n",
        "{}",
        text(&o)
    );
    // Nothing more to do.
    let o = xin(
        dir,
        &["store", "gc", "--prune", "--before", "2099-01-01", "--yes"],
    );
    assert!(
        text(&o).contains("pruned:    0 of 2 snapshot(s) forgotten"),
        "{}",
        text(&o)
    );
}

/// D-148: plain GC keeps the outputs of every snapshot; `--trim` deletes those of snapshots
/// outside the retention window, only with `--yes`. Here every version of `mid` but HEAD's
/// goes, `top` (the target, the same output each time) stays.
#[test]
fn trim_deletes_the_outputs_of_snapshots_outside_the_window() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for n in [1000, 2000, 3000] {
        project(
            dir,
            &[
                ("mid", "r1", &format!("seq 1 {n} > big")),
                ("top", "mid", "echo top > f"),
            ],
        );
        let o = xin(dir, &["build"]);
        assert!(o.status.success(), "{}", text(&o));
    }
    let o = xin(dir, &["store", "gc", "-n"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("3 in the history, all keeping their outputs"),
        "{out}"
    );
    assert!(out.contains(" live, 0 would be deleted"), "{out}");
    // Today is inside the default window.
    let o = xin(dir, &["store", "gc", "--trim", "-v"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert_eq!(
        out.lines().filter(|l| l.ends_with("today")).count(),
        3,
        "{out}"
    );
    assert!(out.contains(" live, 0 would be deleted"), "{out}");
    // Before a date in the future: only HEAD is inside. Without --yes, a dry run.
    let trim = ["store", "gc", "--trim", "-v", "--before", "2099-01-01"];
    let o = xin(dir, &trim);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("1 inside the retention window"), "{out}");
    assert!(out.contains(" live, 2 would be deleted"), "{out}");
    assert!(out.contains("dry run: nothing was deleted"), "{out}");
    let o = xin(dir, &[&trim[..], &["--yes"]].concat());
    let out = text(&o);
    assert!(
        o.status.success() && out.contains(" live, 2 deleted"),
        "{out}"
    );
    // The history stays, and an intermediate is rebuilt on demand.
    let o = xin(dir, &["snapshot", "list"]);
    let listed = String::from_utf8_lossy(&o.stdout);
    assert_eq!(listed.lines().count(), 4, "a header and three: {listed}");
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(dir.join("results/top/f")).unwrap(),
        "top\n"
    );
}

/// D-115, D-151: an ephemeral job's outputs go once what uses them is done, even for HEAD;
/// the next build doesn't make them again until a job that uses them has to run.
#[test]
fn ephemeral_outputs_are_made_again_only_when_needed() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    let graph = |top: &str| {
        let text = fs::read_to_string(dir.join("xin.json")).unwrap();
        let (head, _) = text.rsplit_once("}}").unwrap();
        let nodes = format!(
            r#",
"mid": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "r1"}}, "script": "seq 1 3000 > big"}}, "meta": {{"ephemeral": true}}}},
"top": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "mid"}}, "script": "{top}"}}}}"#
        );
        fs::write(dir.join("xin.json"), format!("{head}{nodes}}}}}")).unwrap();
    };
    graph("cat $in_r/big > f");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");

    // HEAD's own intermediate goes: the build removes it once `top` is done (D-151),
    // and GC finds nothing left.
    assert!(
        out.contains("removed the outputs of ephemeral mid ("),
        "{out}"
    );
    // `xin job show` says so: ephemeral, and its output gone; `top` neither.
    let o = xin(dir, &["job", "show", "mid"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("state    ") && l.ends_with(", ephemeral)")),
        "{out}"
    );
    assert!(
        out.lines()
            .any(|l| l.starts_with("outputs  ") && l.ends_with("  (not in the store)")),
        "{out}"
    );
    let o = xin(dir, &["job", "show", "top"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        !out.contains("ephemeral") && !out.contains("not in the store"),
        "{out}"
    );
    // In JSON: `ephemeral`, and `present` for each output.
    let show_json = |job: &str| {
        let o = xin(dir, &["job", "show", "--json", job]);
        assert!(o.status.success(), "{}", text(&o));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let json = show_json("mid");
    assert!(json.contains("\"ephemeral\": true"), "{json}");
    assert!(json.contains("\"present\": false"), "{json}");
    let json = show_json("top");
    assert!(json.contains("\"ephemeral\": false"), "{json}");
    assert!(json.contains("\"present\": true"), "{json}");
    let o = xin(dir, &["store", "gc", "-n"]);
    assert!(
        text(&o).contains(" live, 0 would be deleted"),
        "{}",
        text(&o)
    );
    // Nothing needs it: it isn't made again. It is known (D-146).
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        !out.lines()
            .any(|l| l.contains("built") && l.contains("mid")),
        "{out}"
    );
    assert!(
        out.lines()
            .any(|l| l.starts_with("known     mid ") && l.ends_with("(its bytes collected)")),
        "{out}"
    );
    let o = xin(dir, &["store", "gc", "-n"]);
    assert!(
        text(&o).contains(" live, 0 would be deleted"),
        "{}",
        text(&o)
    );

    // `top` changes and has to run: `mid` is made first, and `top` reads it.
    graph("echo v2; cat $in_r/big > f");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let line = out
        .lines()
        .find(|l| l.starts_with("built") && l.contains("mid"))
        .unwrap_or_else(|| panic!("{out}"));
    assert!(
        line.ends_with("(its outputs weren't here, top needs them: same output as before)"),
        "{line}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("results/top/f"))
            .unwrap()
            .lines()
            .count(),
        3000
    );
}

/// D-151: an ephemeral job's outputs stay while a job that uses them failed (it will want
/// them again once fixed), and while the result view links them.
#[test]
fn ephemeral_outputs_stay_while_still_wanted() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    let graph = |top: &str| {
        let text = fs::read_to_string(dir.join("xin.json")).unwrap();
        let (head, _) = text.rsplit_once("}}").unwrap();
        let nodes = format!(
            r#",
"mid": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "r1"}}, "script": "seq 1 3000 > big"}}, "meta": {{"ephemeral": true}}}},
"top": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "mid"}}, "script": "{top}"}}}}"#
        );
        fs::write(dir.join("xin.json"), format!("{head}{nodes}}}}}")).unwrap();
    };
    let removed = |out: &str| out.contains("removed the outputs of ephemeral");

    // `top` fails: `mid` stays for the fixed `top`, which then doesn't make it again.
    graph("cat $in_r/big > f; exit 1");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(!removed(&out), "{out}");
    graph("cat $in_r/big > f");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        !out.lines()
            .any(|l| l.starts_with("built") && l.contains("mid")),
        "{out}"
    );
    assert!(
        out.contains("removed the outputs of ephemeral mid ("),
        "{out}"
    );

    // Built as a target, the view links it: made again, and it stays.
    let o = xin(dir, &["build", "mid"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(!removed(&out), "{out}");
    assert_eq!(
        fs::read_to_string(dir.join("results-adhoc/mid/big"))
            .unwrap()
            .lines()
            .count(),
        3000
    );
}

/// D-115 for a fetch: GC collects an ephemeral download even for HEAD; the next build
/// downloads it again only when a job that uses it has to run.
#[test]
fn ephemeral_fetches_are_downloaded_again_only_when_needed() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    let data: String = (1..=3000).map(|i| format!("{i}\n")).collect();
    fs::write(dir.join("big.txt"), data).unwrap();
    let url = format!("file://{}", dir.join("big.txt").display());
    let graph = |top: &str| {
        let text = fs::read_to_string(dir.join("xin.json")).unwrap();
        let (head, _) = text.rsplit_once("}}").unwrap();
        let nodes = format!(
            r#",
"dl": {{"kind": "fetch", "drv": {{"url": "{url}"}}, "meta": {{"ephemeral": true}}}},
"top": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "dl"}}, "script": "{top}"}}}}"#
        );
        fs::write(dir.join("xin.json"), format!("{head}{nodes}}}}}")).unwrap();
    };
    graph("cat $in_r > f");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");

    // HEAD's own download goes: the build removes it once `top` is done (D-151),
    // and GC finds nothing left.
    assert!(
        out.contains("removed the outputs of ephemeral dl ("),
        "{out}"
    );
    let o = xin(dir, &["store", "gc", "-n"]);
    assert!(
        text(&o).contains(" live, 0 would be deleted"),
        "{}",
        text(&o)
    );
    // Nothing needs it: it isn't downloaded again.
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("known     dl ") && l.ends_with("(its bytes collected)")),
        "{out}"
    );

    // `top` changes and has to run: `dl` is downloaded first, and `top` reads it.
    graph("echo v2; cat $in_r > f");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("fetched   dl ") && l.contains("(downloaded")),
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("results/top/f"))
            .unwrap()
            .lines()
            .count(),
        3000
    );
}

/// D-115, D-151 for a fetch placed in a shared store, with the job that reads it placed there
/// too: the build leaves the download to that store's GC (D-151), and GC there collects it,
/// while the job's output stays.
#[test]
fn an_ephemeral_fetch_placed_in_another_store_goes_with_its_gc() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = &tmp.path().join("p");
    fs::create_dir(dir).unwrap();
    let lab = tmp.path().join("lab");
    let o = xin(
        tmp.path(),
        &["store", "init", "--shared", lab.to_str().unwrap()],
    );
    assert!(o.status.success(), "{}", text(&o));
    project(dir, &[]);
    let data: String = (1..=3000).map(|i| format!("{i}\n")).collect();
    fs::write(dir.join("big.txt"), data).unwrap();
    let url = format!("file://{}", dir.join("big.txt").display());
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let (head, _) = graph.rsplit_once("}}").unwrap();
    let head = head.replacen(
        r#""nodes""#,
        &format!(
            r#""stores": [{{"name": "lab", "path": "{}"}}], "nodes""#,
            lab.display()
        ),
        1,
    );
    let nodes = format!(
        r#",
"dl": {{"kind": "fetch", "drv": {{"url": "{url}"}}, "meta": {{"ephemeral": true, "store": "lab"}}}},
"top": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "dl"}}, "script": "cat $in_r > f"}}, "meta": {{"store": "lab"}}}}"#
    );
    fs::write(dir.join("xin.json"), format!("{head}{nodes}}}}}")).unwrap();

    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("(downloaded into store lab"), "{out}");
    // Not in the project store: the build leaves it to lab's GC.
    assert!(!out.contains("removed the outputs of ephemeral"), "{out}");
    let present = |job: &str| {
        let o = xin(dir, &["job", "show", "--json", job]);
        let json = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(
            o.status.success() && json.contains(&format!("\"store_path\": \"{}\"", lab.display())),
            "{}",
            text(&o)
        );
        json.contains("\"present\": true")
    };
    assert!(present("dl") && present("top"));

    // The project's GC drops its stubs into lab and refreshes its root there; lab's GC then
    // collects the download, which no snapshot keeps. `top`'s output stays.
    let o = xin(dir, &["store", "gc"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(
        tmp.path(),
        &["--store", lab.to_str().unwrap(), "store", "gc"],
    );
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(!out.contains(" 0 deleted"), "{out}");
    assert!(!present("dl"), "the ephemeral download is still in lab");
    assert!(present("top"));
    assert_eq!(
        fs::read_to_string(dir.join("results/top/f"))
            .unwrap()
            .lines()
            .count(),
        3000
    );
    Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(tmp.path())
        .status()
        .unwrap();
}

/// D-115 for a netbuild: GC collects its output even for HEAD; the next build runs it again
/// only when a job that uses it has to run, and its pin still holds.
#[test]
fn ephemeral_netbuilds_are_made_again_only_when_needed() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    let graph = |top: &str| {
        let text = fs::read_to_string(dir.join("xin.json")).unwrap();
        let (head, _) = text.rsplit_once("}}").unwrap();
        let nodes = format!(
            r#",
"net": {{"kind": "netbuild", "drv": {{"base": "base", "script": "seq 1 3000 > big"}}, "meta": {{"ephemeral": true}}}},
"top": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "net"}}, "script": "{top}"}}}}"#
        );
        fs::write(dir.join("xin.json"), format!("{head}{nodes}}}}}")).unwrap();
    };
    graph("cat $in_r/big > f");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");

    // HEAD's own netbuild output goes: the build removes it once `top` is done (D-151),
    // and GC finds nothing left.
    assert!(
        out.contains("removed the outputs of ephemeral net ("),
        "{out}"
    );
    let o = xin(dir, &["store", "gc", "-n"]);
    assert!(
        text(&o).contains(" live, 0 would be deleted"),
        "{}",
        text(&o)
    );
    // Nothing needs it: it doesn't run again.
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("known     net ") && l.ends_with("(its bytes collected)")),
        "{out}"
    );

    // `top` changes and has to run: `net` runs first, gives its pin, and `top` reads it.
    graph("echo v2; cat $in_r/big > f");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("built") && l.contains(" net ")),
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("results/top/f"))
            .unwrap()
            .lines()
            .count(),
        3000
    );
}

/// D-115: an ephemeral netbuild that gives another output when made again fails against its
/// pin, and the job that needed it fails with it.
#[test]
fn an_ephemeral_netbuild_that_changes_its_output_fails_loudly() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    let graph = |top: &str| {
        let text = fs::read_to_string(dir.join("xin.json")).unwrap();
        let (head, _) = text.rsplit_once("}}").unwrap();
        let nodes = format!(
            r#",
"net": {{"kind": "netbuild", "drv": {{"base": "base", "script": "cat /proc/sys/kernel/random/uuid > big"}}, "meta": {{"ephemeral": true}}}},
"top": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "net"}}, "script": "{top}"}}}}"#
        );
        fs::write(dir.join("xin.json"), format!("{head}{nodes}}}}}")).unwrap();
    };
    graph("cat $in_r/big > f");
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(xin(dir, &["store", "gc"]).status.success());
    graph("echo v2; cat $in_r/big > f");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(
        out.contains("its input net had to run again")
            && out.contains("its output is not the expected one")
            && out.contains("xin lock update 'net'"),
        "{out}"
    );
}

/// Whether the project store has a manifest for the object whose short hash is `short`.
fn has_manifest(dir: &Path, short: &str) -> bool {
    fn find(p: &Path, short: &str) -> bool {
        fs::read_dir(p).is_ok_and(|it| {
            it.flatten().any(|e| {
                if e.path().is_dir() {
                    find(&e.path(), short)
                } else {
                    let name = e.file_name().to_string_lossy().into_owned();
                    name.starts_with(short) && name.ends_with(".json")
                }
            })
        })
    }
    find(&dir.join(".xin/store/m"), short)
}

/// The short output hash on job `id`'s line of a build's output.
fn output_of(out: &str, id: &str) -> String {
    out.lines()
        .find(|l| l.split_whitespace().nth(1) == Some(id))
        .and_then(|l| l.split_whitespace().nth(2))
        .unwrap_or_else(|| panic!("no line for {id}:\n{out}"))
        .to_owned()
}

/// D-146: GC collects an output but keeps its manifest; the job is known without its bytes.
/// Prune removes the manifests of outputs no kept snapshot names.
#[test]
fn gc_keeps_manifests_and_prune_removes_them() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[("j", "r1", "echo one > f")]);
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let v1 = output_of(&text(&o), "j");
    project(dir, &[("j", "r1", "echo two > f")]);
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let v2 = output_of(&text(&o), "j");

    // Version 1's snapshot goes, then its output: its manifest stays.
    let prune = ["store", "gc", "--prune", "--before", "2099-01-01", "--yes"];
    let o = xin(dir, &prune);
    assert!(o.status.success(), "{}", text(&o));
    assert!(has_manifest(dir, &v1) && has_manifest(dir, &v2));

    // Version 1 again: known from its realisation, nothing runs; its bytes come only when
    // something needs them. It is the target here, so it runs again for them.
    project(dir, &[("j", "r1", "echo one > f")]);
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.lines()
            .any(|l| l.starts_with("built     j ") && l.ends_with("same output as before)")),
        "{out}"
    );
    assert_eq!(output_of(&out, "j"), v1);

    // Back to version 2 and its output collected: prune removes version 1's manifest (only
    // pruned snapshots named it) once its output is gone.
    project(dir, &[("j", "r1", "echo two > f")]);
    assert!(xin(dir, &["build"]).status.success());
    let o = xin(dir, &prune);
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        has_manifest(dir, &v1),
        "its output was still here when pruning"
    );
    let o = xin(dir, &prune);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    // Also those of what else only pruned snapshots had (their graphs).
    assert!(out.contains("manifests: "), "{out}");
    assert!(!has_manifest(dir, &v1) && has_manifest(dir, &v2));
}

/// D-116: the program's `xin.project.retention` decides which snapshots trimming and pruning keep: here the
/// last two, no activity window; prune follows it.
#[test]
fn the_program_declares_its_retention() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for n in 1..=4 {
        fs::write(
            dir.join("xinfile.py"),
            format!("import xin\nxin.project.retention(days=None, last=2)\nxin.literal(\"a\", \"{n}\")\n"),
        )
        .unwrap();
        let o = xin(dir, &["build"]);
        assert!(o.status.success(), "{}", text(&o));
    }
    let o = xin(dir, &["store", "gc", "--trim", "-v"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("4 in the history, 2 inside the retention window keeping their outputs"),
        "{out}"
    );
    assert!(out.contains("HEAD, last 2"), "{out}");
    let o = xin(dir, &["store", "gc", "--prune"]);
    assert!(
        text(&o).contains("pruned:    2 of 4 snapshot(s) would be forgotten"),
        "{}",
        text(&o)
    );
    // Twice is an error, and says where.
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nxin.project.retention(last=2)\nxin.project.retention(last=3)\n",
    )
    .unwrap();
    let o = xin(dir, &["build"]);
    assert!(
        !o.status.success() && text(&o).contains("xin.project.retention is declared twice"),
        "{}",
        text(&o)
    );
}

/// D-115: an ephemeral job that gives another output when made again (a bug in the job) fails
/// the job that needed it, loudly: the conflict, and why the job that needed it can't run.
#[test]
fn an_ephemeral_job_that_changes_its_output_fails_loudly() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    fs_err::os::unix::fs::symlink("busybox", dir.join("base/bin/od")).unwrap();
    let graph = |top: &str| {
        let text = fs::read_to_string(dir.join("xin.json")).unwrap();
        let (head, _) = text.rsplit_once("}}").unwrap();
        let nodes = format!(
            r#",
"mid": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "r1"}}, "script": "od -An -N16 -tx1 /dev/urandom > big"}}, "meta": {{"ephemeral": true}}}},
"top": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "mid"}}, "script": "{top}"}}}}"#
        );
        fs::write(dir.join("xin.json"), format!("{head}{nodes}}}}}")).unwrap();
    };
    graph("cat $in_r/big > f");
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(xin(dir, &["store", "gc"]).status.success());

    graph("echo v2; cat $in_r/big > f");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    let mid = out
        .lines()
        .find(|l| l.starts_with("built") && l.contains("mid"))
        .unwrap_or_else(|| panic!("{out}"));
    assert!(mid.contains("CONFLICT"), "{mid}");
    assert!(out.contains("its input mid had to run again (its outputs aren't here, and no remote has them), and it gave other outputs (out: oh_"), "{out}");
    assert!(out.contains("mid isn't deterministic, so its outputs can't be made again: make it deterministic, or keep its outputs (drop ephemeral=True)"), "{out}");
    assert!(!out.contains("xin job log 'top'"), "top never ran: {out}");
    // From now on its recipe has two results: blocked until resolved (D-4).
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(
        !o.status.success() && out.contains("BLOCKED   mid: conflicting realisations"),
        "{out}"
    );
}

/// A project store that is a link to where the store no longer is (it moved on, or its disk is
/// not mounted): commands say where the link leads and how to repair it, relative links
/// included; none makes a new store in its place.
#[test]
fn a_store_link_to_nothing_says_how_to_repair_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    fs::create_dir_all(dir.join(".xin")).unwrap();
    fs_err::os::unix::fs::symlink("../../gone", dir.join(".xin/store")).unwrap();
    for args in [&["store", "attach"][..], &["snapshot", "list"]] {
        let o = xin(&dir, args);
        let t = text(&o);
        assert!(!o.status.success(), "{args:?}: {t}");
        let want = format!(
            ".xin/store is a link to {}, but nothing is there",
            tmp.path().join("gone").display()
        );
        assert!(t.contains(&want), "{args:?}: {t}");
        assert!(
            t.contains("ln -sfn <new place> .xin/store"),
            "{args:?}: {t}"
        );
    }
    assert!(!tmp.path().join("gone").exists());
}

/// Naming a snapshot, looking at it by its name, prefix or place in the history, comparing two,
/// and laying one out: each finds the same snapshot, and says what is wrong otherwise.
#[test]
fn snapshots_are_named_shown_linked_and_compared() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let ok = |args: &[&str]| {
        let o = xin(dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    let fails = |args: &[&str], why: &str| {
        let o = xin(dir, args);
        assert!(
            !o.status.success() && text(&o).contains(why),
            "{args:?}: {}",
            text(&o)
        );
    };
    project(
        dir,
        &[("j", "r1", "cat $in_r > f"), ("gone", "r1", "echo > f")],
    );
    ok(&["build"]);
    let first = fs::read_to_string(dir.join("xin.json")).unwrap();
    ok(&["snapshot", "bookmark", "v1"]);
    project(
        dir,
        &[("j", "r2", "cat $in_r > f"), ("new", "r1", "echo new > f")],
    );
    ok(&["build"]);

    // The names, and what they lead to.
    let list = ok(&["snapshot", "bookmark"]);
    let row: Vec<&str> = list.lines().last().unwrap().split_whitespace().collect();
    assert_eq!(row[0], "v1", "{list}");
    let id = row[3];
    assert_eq!(id.len(), 8, "{list}");
    let show = ok(&["snapshot", "show", "v1"]);
    assert_eq!(show, ok(&["snapshot", "show", id]));
    assert_eq!(show, ok(&["snapshot", "show", "HEAD~1"]));
    assert!(show.contains("[bookmark v1]"), "{show}");
    assert_eq!(ok(&["snapshot", "show", "--graph", "v1"]), first);
    fails(
        &["snapshot", "show", "HEAD~7"],
        "HEAD~7: the history has only 2 entries",
    );
    fails(
        &["snapshot", "show", "--source", "x.py"],
        "no sources recorded",
    );

    // A name is moved only when told to.
    ok(&["snapshot", "bookmark", "v1", "HEAD~1"]);
    fails(
        &["snapshot", "bookmark", "v1"],
        "bookmark v1 already exists",
    );
    assert_eq!(show, ok(&["snapshot", "show", "v1"]));

    let diff = ok(&["snapshot", "diff", "v1"]);
    let line = |mark: &str, id: &str| {
        diff.lines()
            .any(|l| l.starts_with(mark) && l.split_whitespace().nth(1) == Some(id))
    };
    assert!(
        line("~", "j") && line("+", "new") && line("-", "gone") && !line("~", "base"),
        "{diff}"
    );

    // The old results, beside the new ones; the view goes with its name.
    ok(&["snapshot", "link", "v1"]);
    let view = dir.join("results@v1");
    assert_eq!(fs::read(view.join("j/f")).unwrap(), b"one");
    assert_eq!(fs::read(dir.join("results/j/f")).unwrap(), b"two");
    let jobs = dir.join("per-job");
    ok(&["snapshot", "link", "v1", jobs.to_str().unwrap(), "--jobs"]);
    assert_eq!(fs::read(jobs.join("j/out/f")).unwrap(), b"one");
    let out = ok(&["snapshot", "bookmark", "-d", "v1"]);
    assert!(
        out.contains("deleted bookmark v1") && out.contains("removed its view"),
        "{out}"
    );
    assert!(!view.exists());
    fails(&["snapshot", "bookmark", "-d", "v1"], "no bookmark \"v1\"");

    // One job through both.
    let history = ok(&["job", "history", "j"]);
    assert_eq!(history.matches("built").count(), 2, "{history}");
    let list = ok(&["snapshot", "list", "-n", "1"]);
    assert!(
        list.contains("1 older snapshot(s) not shown: `xin snapshot list -n 2`"),
        "{list}"
    );
    // Not in the latest snapshot: the error says how to find where it was.
    let o = xin(dir, &["job", "show", "gone", "--snap", "HEAD"]);
    let out = text(&o);
    assert!(
        !o.status.success() && out.contains("gone is not a job of snapshot"),
        "{out}"
    );
}

/// The command a history suggests for the rest of it works pasted into a shell, where `*` is
/// the shell's.
#[test]
fn a_history_of_a_glob_suggests_it_quoted() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for script in ["echo 1 > f", "echo 2 > f"] {
        project(dir, &[("j/a", "r1", script), ("j/b", "r1", "echo > f")]);
        assert!(xin(dir, &["build"]).status.success());
    }
    let o = xin(dir, &["job", "history", "j/*", "-n", "1"]);
    let out = text(&o);
    assert!(
        out.contains("1 older snapshot(s) not shown: `xin job history 'j/*' -n 2`"),
        "{out}"
    );
    assert_eq!(out.matches("\tj/").count(), 2, "{out}");
}

/// `xin job show` names the job an input comes from as the graph does, also when other jobs
/// have the same content.
#[test]
fn an_input_is_from_the_job_the_graph_names() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let same = "echo same > f";
    project(
        dir,
        &[("a", "r1", same), ("b", "r2", same), ("c", "b", same)],
    );
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let head = graph.strip_suffix("}}").unwrap();
    fs::write(
        dir.join("xin.json"),
        format!(
            r#"{head},
"use": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"l": ["c", "a"], "m": {{"k": "b"}}, "x": "b", "y": "c"}}, "script": "echo $1 > f", "args": [{{"input": "x"}}]}}}}}}}}"#
        ),
    )
    .unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    let o = xin(dir, &["job", "show", "use"]);
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    let words: Vec<Vec<&str>> = out
        .lines()
        .skip_while(|l| !l.starts_with("inputs "))
        .take(7)
        .map(|l| l.trim_start_matches("inputs").split_whitespace().collect())
        .collect();
    assert_eq!(words[1][0], "c", "{out}");
    assert_eq!(words[2][0], "a", "{out}");
    assert_eq!(words[4][..2], ["k:", "b"], "{out}");
    assert_eq!(words[5][..2], ["x", "b"], "{out}");
    assert_eq!(words[6][..2], ["y", "c"], "{out}");
    let o = xin(dir, &["job", "show", "--json", "use"]);
    let json = String::from_utf8_lossy(&o.stdout).into_owned();
    let inputs = &json[json.find("\"inputs\"").unwrap()..];
    let jobs: Vec<&str> = inputs
        .split("\"job\": \"")
        .skip(1)
        .take(5)
        .map(|s| s.split('"').next().unwrap())
        .collect();
    assert_eq!(jobs, ["c", "a", "b", "b", "c"], "{json}");
}

/// Build, and kill xin once the build is in the history (it must take a while).
fn killed_build(dir: &Path) {
    let mut child = Command::new(XIN)
        .args(["--no-status", "build"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !text(&xin(dir, &["snapshot", "times"])).contains("no result yet") {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(50));
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

/// A build killed before its result: what it did to the lock and the jobs isn't known, so
/// nothing is called changed or gone because of it.
#[test]
fn a_build_without_a_result_changed_nothing() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let ok = |args: &[&str]| {
        let o = xin(dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    fs::write(dir.join("data"), "data").unwrap();
    // With a download, whose hash the first build puts in the lock.
    let jobs = |script: &str| {
        project(dir, &[("j", "r1", "echo > f"), ("slow", "r2", script)]);
        let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
        let head = graph.strip_suffix("}}").unwrap();
        let url = format!("file://{}/data", dir.display());
        fs::write(
            dir.join("xin.json"),
            format!(r#"{head}, "dl": {{"kind": "fetch", "drv": {{"url": "{url}"}}}}}}}}"#),
        )
        .unwrap();
    };
    jobs("echo > f");
    ok(&["build"]);
    let first = ok(&["snapshot", "show"]);
    assert!(first.contains("(changed by this run"), "{first}");
    jobs("sleep 30; echo > f");
    killed_build(dir);

    let lock = |show: &str| {
        let line = show.lines().find(|l| l.starts_with("  lock ")).unwrap();
        line.split_whitespace().nth(1).unwrap().to_owned()
    };
    let show = ok(&["snapshot", "show"]);
    assert!(!show.contains("changed by this run"), "{show}");
    assert_eq!(lock(&show), lock(&first), "{show}");
    assert!(show.contains("no result yet"), "{show}");

    for args in [["HEAD~1", "HEAD"], ["HEAD", "HEAD~1"]] {
        let diff = ok(&["snapshot", "diff", args[0], args[1]]);
        assert!(
            diff.contains("~ the graph changed") && diff.contains("no result yet"),
            "{diff}"
        );
        assert!(
            !diff.contains("lock file changed")
                && !diff
                    .lines()
                    .any(|l| l.starts_with("- ") || l.starts_with("+ "))
                && !diff.contains("unchanged"),
            "{diff}"
        );
    }

    // The next build has the inputs of the last one with a result, also when that one is
    // further back than what is listed.
    jobs("echo again > f");
    ok(&["build"]);
    for n in ["1", "2", "3"] {
        let o = xin(dir, &["snapshot", "list", "-n", n]);
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        let row: Vec<&str> = out.lines().last().unwrap().split('\t').collect();
        assert_eq!((row[2], row[5]), ("HEAD", "0"), "{out}");
    }
}

/// Write `fields` (`"sources": …`) into the project's `xin.json`.
fn with_fields(dir: &Path, fields: &str) {
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    let rest = graph.strip_prefix("{\"xin\": 1,").unwrap();
    fs::write(
        dir.join("xin.json"),
        format!("{{\"xin\": 1, {fields},{rest}"),
    )
    .unwrap();
}

/// A clone says which of the snapshot's sources it doesn't have, and only those.
#[test]
fn a_clone_says_what_it_left_out() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("a.py"), "a").unwrap();
    fs::write(tmp.path().join("outside.py"), "o").unwrap();
    let clone = |sources: &str, to: &str| {
        project(&dir, &[("j", "r1", "cat $in_r > f")]);
        with_fields(&dir, &format!("\"sources\": {sources}"));
        let o = xin(&dir, &["build"]);
        assert!(o.status.success(), "{}", text(&o));
        let o = xin(&dir, &["snapshot", "clone", "HEAD", to]);
        assert!(o.status.success(), "{}", text(&o));
        text(&o)
    };
    let out = clone(
        r#"["a.py", "gone.py", "../outside.py", "xin.json", "xin.lock"]"#,
        "../all",
    );
    assert!(
        out.contains(": 1 source file(s), xin.json, xin.lock, 2 ingested input(s) linked\n")
            && out.contains("gone when the snapshot was made: gone.py\n")
            && out.contains("left out (not a path inside the project): ../outside.py\n")
            && !out.contains("no sources recorded")
            // Nothing used it.
            && out.contains("not ingested by that build (a build there does, if it's there): r2\n")
            && !out.contains("no longer in the store"),
        "{out}"
    );
    let all = tmp.path().join("all");
    assert_eq!(fs::read(all.join("a.py")).unwrap(), b"a");
    assert_eq!(
        fs::read(all.join("xin.json")).unwrap(),
        fs::read(dir.join("xin.json")).unwrap()
    );
    assert_eq!(fs::read(all.join("results/j/f")).unwrap(), b"one");
    // The snapshot is in two histories now.
    let o = xin(&dir, &["snapshot", "diff", "HEAD", "HEAD"]);
    assert!(text(&o).contains(" UTC, 2 builds)  HEAD\n"), "{}", text(&o));

    for (i, sources) in [r#"["xin.json"]"#, r#"["../outside.py"]"#, r#"["gone.py"]"#]
        .iter()
        .enumerate()
    {
        let out = clone(sources, &format!("../clone{i}"));
        assert!(!out.contains("no sources recorded"), "{sources}: {out}");
    }
    let out = clone("[]", "../none");
    assert!(
        out.contains("no sources recorded") && !out.contains("left out"),
        "{out}"
    );
    // Data that is gone from the store.
    let object = fs::canonicalize(tmp.path().join("none/r1")).unwrap();
    let object = object
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n.len() == 64))
        .unwrap();
    let ok = Command::new("chmod")
        .arg("-R")
        .arg("u+w")
        .arg(object)
        .status();
    assert!(ok.unwrap().success());
    fs::remove_dir_all(object).unwrap_or_else(|_| fs::remove_file(object).unwrap());
    let o = xin(&dir, &["snapshot", "clone", "HEAD", "../without"]);
    let out = text(&o);
    assert!(
        o.status.success()
            && out.contains(
                "ingested data no longer in the store (a build there ingests it again, if it's there): r1\n"
            ),
        "{out}"
    );
    assert!(fs::symlink_metadata(tmp.path().join("without/r1")).is_err());
    let o = xin(&dir, &["snapshot", "clone", "HEAD", "../none"]);
    assert!(
        !o.status.success() && text(&o).contains("only makes a new directory"),
        "{}",
        text(&o)
    );
}

/// The run behind a cached job is the one its result was from then: not a later one, nor a
/// check's.
#[test]
fn a_cached_job_has_the_time_of_the_run_before_it() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let ok = |args: &[&str]| {
        let o = xin(dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        o
    };
    project(dir, &[("j", "r1", "cat $in_r > f")]);
    // The record of j's run in a snapshot, and how the build went.
    let record = |snap: &str| -> String {
        let o = ok(&["snapshot", "times", snap, "--json"]);
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        let at = out
            .find("\"record\": \"")
            .unwrap_or_else(|| panic!("{out}"));
        out[at..].split('"').nth(3).unwrap().to_owned()
    };
    ok(&["build"]);
    ok(&["build"]);
    ok(&["store", "forget", "j"]);
    ok(&["build"]);
    ok(&["check", "j"]);
    ok(&["build"]);
    let runs: Vec<String> = ["HEAD~3", "HEAD~2", "HEAD~1", "HEAD"].map(record).into();
    assert_eq!(runs[0], runs[1], "{runs:?}");
    assert_ne!(runs[1], runs[2], "{runs:?}");
    assert_eq!(runs[2], runs[3], "{runs:?}");

    let head = |snap: &str| {
        let o = ok(&["snapshot", "times", snap]);
        String::from_utf8_lossy(&o.stderr).into_owned()
    };
    let (ran, cached) = (head("HEAD~3"), head("HEAD~2"));
    let words: Vec<&str> = ran.split_whitespace().collect();
    assert_eq!(words[2..4], ["finished", "in"], "{ran}");
    assert!(
        words[4]
            .strip_suffix("s:")
            .is_some_and(|w| w.parse::<f64>().is_ok()),
        "{ran}"
    );
    assert!(
        ran.contains(": 1 job(s) ran, ") && ran.ends_with(" in all (2 input(s) not shown)\n"),
        "{ran}"
    );
    assert!(
        cached.ends_with(": 0 job(s) ran (2 input(s) not shown)\n"),
        "{cached}"
    );
}

/// The histories' columns: names, targets, the commit, changed inputs, what changed for a job
/// and why it failed; and the same in the head of a snapshot and of a diff.
#[test]
fn histories_name_what_was_built() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let ok = |args: &[&str]| {
        let o = xin(dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        String::from_utf8_lossy(&o.stdout).into_owned()
    };
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(o.status.success(), "git {args:?}: {}", text(&o));
        String::from_utf8_lossy(&o.stdout).trim().to_owned()
    };
    git(&["init", "-q"]);
    fs::write(dir.join(".gitignore"), ".xin\nresults*\nxin.*\nr1\nbase\n").unwrap();
    project(
        dir,
        &[("j", "r1", "cat $in_r > f"), ("k", "r2", "echo > f")],
    );
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "one"]);
    let commit = git(&["rev-parse", "HEAD"])[..10].to_owned();
    ok(&["build"]);
    ok(&["snapshot", "bookmark", "v1"]);
    fs::write(dir.join("r1"), "changed").unwrap();
    fs::write(dir.join("r2"), "changed").unwrap();
    ok(&["build", "j"]);
    project(
        dir,
        &[
            ("j", "r1", "cat $in_r > f"),
            ("k", "r2", "echo why >&2; exit 7"),
        ],
    );
    assert!(!xin(dir, &["build"]).status.success());

    let rows = |out: String| -> Vec<Vec<String>> {
        out.lines()
            .skip(1)
            .map(|l| l.split('\t').map(str::to_owned).collect())
            .collect()
    };
    let list = rows(ok(&["snapshot", "list"]));
    let columns: Vec<[&str; 4]> = list
        .iter()
        .map(|r| [&*r[2], &*r[3], &*r[4], &*r[5]])
        .collect();
    let clean = format!("git {commit}");
    let dirty = format!("git {commit} (dirty)");
    // `project` writes r1 and r2 again.
    assert_eq!(
        columns,
        [
            ["v1", "default", &clean, "3"],
            ["", "j", &dirty, "1"],
            ["HEAD", "default", &clean, "2"],
        ],
        "{list:?}"
    );
    assert_eq!(rows(ok(&["snapshot", "list", "-n", "1"]))[0], list[2]);

    let cells = |rows: Vec<Vec<String>>, at: &[usize]| -> Vec<String> {
        rows.iter()
            .map(|r| at.iter().map(|&i| &*r[i]).collect::<Vec<_>>().join("|"))
            .collect()
    };
    // State, changed, note.
    assert_eq!(
        cells(rows(ok(&["job", "history", "j"])), &[3, 5, 8]),
        ["built||", "built|*|", "cached|*|"]
    );
    assert_eq!(
        cells(rows(ok(&["job", "history", "k"])), &[2, 3, 5, 8]),
        ["v1|built||", "HEAD|failed||exit code 7"]
    );
    let all = ok(&["job", "history", "*"]);
    assert_eq!(all.split('\t').nth(3), Some("JOB"), "{all}");
    assert_eq!(
        cells(rows(all), &[3]),
        [
            "base", "j", "k", "r1", "r2", "base", "j", "r1", "base", "j", "k", "r1", "r2"
        ]
    );
    let none = ok(&["job", "history", "nope*"]);
    assert_eq!(none, "nope*: no job matches in the last 3 snapshot(s)\n");

    let show = ok(&["snapshot", "show", "v1"]);
    assert!(show.contains(&format!("  vcs     {clean}\n")), "{show}");
    let diff = ok(&["snapshot", "diff", "v1", "HEAD~1"]);
    let (a, b) = {
        let mut lines = diff.lines();
        (lines.next().unwrap(), lines.next().unwrap())
    };
    assert!(
        a.starts_with("--- ") && a.contains(" UTC  v1 (set ") && !a.contains("also"),
        "{diff}"
    );
    assert!(
        b.starts_with("+++ ") && b.ends_with(" UTC  HEAD~1"),
        "{diff}"
    );
    assert!(
        !diff.contains("~ the graph changed") && diff.ends_with("(1 job(s) unchanged)\n"),
        "{diff}"
    );
    assert!(ok(&["snapshot", "diff", "v1"]).contains("~ the graph changed"));

    // Not a snapshot: too short for a hash, or none starts so.
    for what in ["abc", "beef0123beef", "nope"] {
        let o = xin(dir, &["snapshot", "show", what]);
        assert!(
            !o.status.success() && text(&o).contains("no snapshot, bookmark or HEAD~n matches"),
            "{}",
            text(&o)
        );
    }
}

/// `xin snapshot link`: what is linked, what can't be, and whether GC keeps it.
#[test]
fn a_linked_snapshot_says_what_is_missing() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    fs::create_dir(&dir).unwrap();
    let link = |args: &[&str]| {
        let o = xin(&dir, &[&["snapshot", "link"], args].concat());
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    project(
        &dir,
        &[
            ("j", "r1", "cat $in_r > f"),
            ("k", "r2", "cat $in_r > f"),
            ("bad", "r1", "exit 3"),
        ],
    );
    assert!(!xin(&dir, &["build"]).status.success());
    // Named after the snapshot, in the project's root.
    let out = link(&["HEAD"]);
    let id = out.split(" of snapshot ").nth(1).unwrap()[..8].to_owned();
    assert!(
        out.contains(&format!("results@{id}/: 2 entries of snapshot {id}\n"))
            && out.contains("left out:\n  bad: failed\n")
            && out.contains("\nprotected: "),
        "{out}"
    );
    assert!(dir.join(format!("results@{id}/j/f")).exists());
    // Per job: base, r1, r2, j and k have outputs.
    let out = link(&["HEAD", "../jobs", "--jobs"]);
    assert!(
        out.contains(&format!("../jobs/: 5 link(s) to snapshot {id}\n"))
            && out.contains("no outputs in that snapshot: bad (failed)\n")
            && !out.contains("not in the store any more")
            && out.contains("not protected: "),
        "{out}"
    );
    // A view's name is kept only in the project.
    assert!(link(&["HEAD", "../results-x"]).contains("not protected: "));
    assert!(link(&["HEAD", "results-x"]).contains("\nprotected: "));
    assert!(link(&["HEAD", "other"]).contains("not protected: "));

    for d in [&*format!("results@{id}"), "results-x"] {
        fs::remove_dir_all(dir.join(d)).unwrap();
    }
    let o = xin(&dir, &["store", "forget", "k"]);
    assert!(o.status.success(), "{}", text(&o));
    let out = link(&["HEAD", "../jobs", "--jobs"]);
    assert!(out.contains("not in the store any more"), "{out}");
    let out = link(&["HEAD"]);
    assert!(
        out.contains(": 1 entry of snapshot ") && out.contains("  k: "),
        "{out}"
    );
}

/// What works on the latest build takes the latest that has a result: of one still running, or
/// killed, no jobs are known. Told to take that one, it says so.
#[test]
fn the_latest_build_is_one_with_a_result() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    fs::create_dir(&dir).unwrap();
    let ok = |args: &[&str]| {
        let o = xin(&dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    let fails = |args: &[&str], why: &str| {
        let o = xin(&dir, args);
        assert!(
            !o.status.success() && text(&o).contains(why),
            "{args:?}: {}",
            text(&o)
        );
    };
    let slow = [
        ("al/j", "r1", "cat $in_r > f"),
        ("slow", "r2", "sleep 30; echo > f"),
    ];
    project(&dir, &slow);
    killed_build(&dir);
    fails(&["check"], "no build has a result yet");
    fails(&["store", "forget", "-n", "al/*"], "none yet");
    fails(
        &["store", "pruned-clone", "../none"],
        "no build has a result yet",
    );

    project(&dir, &[slow[0], ("slow", "r2", "echo > f")]);
    ok(&["build"]);
    project(&dir, &slow);
    killed_build(&dir);
    let show = ok(&["snapshot", "show", "HEAD~1"]);
    let built = &show.split("snap_").nth(1).unwrap()[..8];

    let out = ok(&["check", "report"]);
    assert!(
        out.contains(&format!("snapshot {built}, built ")) && out.contains(": 2 jobs"),
        "{out}"
    );
    let out = ok(&["check", "al/j"]);
    assert!(
        out.contains(&format!("checking 1 job of snapshot {built}")) && out.contains("1 same"),
        "{out}"
    );
    let out = ok(&["store", "forget", "-n", "al/*"]);
    assert!(
        out.contains("would go al/j") && out.contains(&format!("from snapshot {built}")),
        "{out}"
    );
    let out = ok(&["job", "history", "al/k"]);
    assert!(out.contains("did you mean: al/j?"), "{out}");
    assert_eq!(
        complete(&dir, &["job", "show", "al/j:"]),
        ["al/j:out\toutput"]
    );
    ok(&["store", "pruned-clone", "../clone", "al/j"]);

    for args in [
        &["check", "--snap", "HEAD"][..],
        &["check", "al/j", "--snap", "HEAD"],
        &["check", "report", "--snap", "HEAD"],
        &["store", "forget", "-n", "al/*", "--snap", "HEAD"],
        &["store", "pruned-clone", "../no", "--snap", "HEAD"],
    ] {
        fails(args, "has no result (xin was killed, or is still running)");
    }
}

/// `xin job diff` file by file: directories without files, links, and outputs that are the
/// same, or that only one side has.
#[test]
fn outputs_are_compared_file_by_file() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let build = |outputs: &str, script: &str| {
        project(dir, &[]);
        let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
        let head = graph.strip_suffix("}}").unwrap();
        fs::write(
            dir.join("xin.json"),
            format!(
                r#"{head}, "j": {{"kind": "build", "drv": {{"base": "base", "outputs": [{outputs}], "script": "{script}"}}}}}}}}"#
            ),
        )
        .unwrap();
        let o = xin(dir, &["build"]);
        assert!(o.status.success(), "{}", text(&o));
    };
    build(
        r#""a", "b", "old""#,
        "cd $out_a; busybox mkdir empty full; echo 1 > full/f; busybox ln -s f link; echo same > s; echo one > n; echo b > $out_b/f; echo > $out_old/f",
    );
    build(
        r#""a", "b", "new""#,
        "cd $out_a; busybox mkdir full; echo 1 > full/f; busybox ln -s g link; echo same > s; echo three > n; echo x > more; echo b > $out_b/f; echo > $out_new/f",
    );
    let o = xin(dir, &["job", "diff", "j"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let at = out.find("  a: ").unwrap_or_else(|| panic!("{out}"));
    let lines: Vec<&str> = out[at..].lines().collect();
    assert_eq!(
        lines[1..5],
        [
            "    only in run 1: empty/",
            "    differs: link  (0 B each)",
            "    differs: n  (4 B vs 6 B)",
            "    only in run 2: more",
        ],
        "{out}"
    );
    assert!(lines[5].starts_with("    compare: "), "{out}");
    assert_eq!(
        lines[6..9],
        [
            "  b: the same",
            "  new: only in run 2",
            "  old: only in run 1"
        ],
        "{out}"
    );
}

/// `xin snapshot link` shows what the snapshot's build was asked for, not all the graph has.
#[test]
fn a_linked_snapshot_has_what_its_build_was_asked_for() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[("a", "r1", "cat $in_r > f"), ("b", "r2", "cat $in_r > f")],
    );
    assert!(xin(dir, &["build"]).status.success());
    assert!(xin(dir, &["build", "a"]).status.success());
    for (snap, to, jobs) in [("HEAD", "one", &["a"][..]), ("HEAD~1", "both", &["a", "b"])] {
        let o = xin(dir, &["snapshot", "link", snap, to]);
        assert!(o.status.success(), "{}", text(&o));
        for j in ["a", "b"] {
            assert_eq!(
                dir.join(to).join(j).join("f").exists(),
                jobs.contains(&j),
                "{to} {j}"
            );
        }
    }
}
