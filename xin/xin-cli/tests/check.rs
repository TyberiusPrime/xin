//! `xin check` (D-93) through the `xin` binary: jobs run again and compared, the order, the
//! evidence that piles up, what a check leaves alone, the report and the diff.
//!
//! Needs bubblewrap, a delegated cgroup scope and `XIN_BOOTSTRAP` (a static busybox), as the
//! sandbox tests do: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not available.

use std::path::Path;
use std::process::{Command, Output};

use fs_err as fs;

const XIN: &str = env!("CARGO_BIN_EXE_xin");

fn xin(dir: &Path, args: &[&str]) -> Output {
    Command::new(XIN)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

/// D-43 for a fetch: its download goes to the store it is placed in, is claimed there, and
/// the project store glues it in; `xin store locations` sees it placed, and a check downloads
/// it again there.
#[test]
fn placed_fetches() {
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
    let served = tmp.path().join("served");
    fs::write(&served, "version 1").unwrap();
    project_with(
        dir,
        &[("here", &[("s", "src")], "cat $in_s > f", "")],
        &[format!(
            r#""src": {{"kind": "fetch", "drv": {{"url": "file://{}"}}, "meta": {{"store": "lab"}}}}"#,
            served.display()
        )],
        &format!(
            r#""stores": [{{"name": "lab", "path": "{}"}}], "#,
            lab.display()
        ),
    );
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("(downloaded into store lab, pinned in xin.lock;"),
        "{out}"
    );
    // `xin job show` names the store and where it is; the output is there.
    let o = xin(dir, &["job", "show", "src"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let lab_line = format!("store    lab  {}", lab.display());
    assert!(out.lines().any(|l| l == lab_line), "{out}");
    let at = format!("{}/o/", lab.display());
    assert!(
        out.lines()
            .any(|l| l.starts_with("outputs  ") && l.contains(&at) && !l.contains("not in")),
        "{out}"
    );
    let o = xin(dir, &["job", "show", "--json", "src"]);
    let json = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(
        json.contains(&format!("\"store_path\": \"{}\"", lab.display()))
            && json.contains("\"present\": true"),
        "{json}"
    );
    let o = xin(dir, &["job", "show", "here"]);
    assert!(!text(&o).contains("store    "), "{}", text(&o));
    let o = xin(dir, &["store", "locations", "verify"]);
    assert!(
        text(&o).contains("every job is where the graph wants it"),
        "{}",
        text(&o)
    );
    // Found there the next time.
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(out.contains("(from store lab;"), "{out}");
    // A check downloads it again into lab, and compares it with lab's claim.
    let o = xin(dir, &["check", "--include", "fetches"]);
    let out = text(&o);
    assert!(o.status.success() && out.contains("same      src"), "{out}");
    let o = xin(
        dir,
        &["check", "--include", "fetches", "--exclude", "placed"],
    );
    assert!(
        text(&o).contains("1 job in another store left out (--include placed)"),
        "{}",
        text(&o)
    );

    // Wanted in the project store now: `xin store locations` moves it home.
    let graph = fs::read_to_string(dir.join("xin.json")).unwrap();
    fs::write(
        dir.join("xin.json"),
        graph.replace(r#", "meta": {"store": "lab"}"#, ""),
    )
    .unwrap();
    let o = xin(dir, &["store", "locations", "verify"]);
    assert!(
        text(&o).contains("MISPLACED src  wants (project)  held by: lab"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["store", "locations", "makeitso"]);
    assert!(
        text(&o).contains("placed    src  lab -> (project)"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["store", "locations", "verify"]);
    assert!(
        text(&o).contains("every job is where the graph wants it"),
        "{}",
        text(&o)
    );
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// A build job: `(id, inputs, script, meta)`.
type Job<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str, &'a str);

/// A project: a busybox base, inputs, and build jobs.
fn project(dir: &Path, jobs: &[Job]) {
    project_with(dir, jobs, &[], "");
}

/// [`project`], with more nodes (`"id": {…}`) and top-level fields (`"stores": […], `).
fn project_with(dir: &Path, jobs: &[Job], extra: &[String], top: &str) {
    let bin = dir.join("base/bin");
    if !bin.exists() {
        fs::create_dir_all(&bin).unwrap();
        fs::copy(
            std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"),
            bin.join("busybox"),
        )
        .unwrap();
        for a in ["sh", "cat", "head", "od", "nproc", "sleep"] {
            fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
        }
    }
    let mut nodes = vec![r#""base": {"kind": "ingest", "drv": {"path": "base"}}"#.to_owned()];
    for (n, t) in [("r1", "one"), ("r2", "two"), ("r3", "three")] {
        fs::write(dir.join(n), t).unwrap();
        nodes.push(format!(
            r#""{n}": {{"kind": "ingest", "drv": {{"path": "{n}"}}}}"#
        ));
    }
    for (id, inputs, script, meta) in jobs {
        let inputs: Vec<String> = inputs
            .iter()
            .map(|(k, v)| format!(r#""{k}": "{v}""#))
            .collect();
        let meta = if meta.is_empty() {
            String::new()
        } else {
            format!(r#", "meta": {meta}"#)
        };
        nodes.push(format!(r#""{id}": {{"kind": "build", "drv": {{"base": "base", "inputs": {{{}}}, "script": "{script}"}}{meta}}}"#, inputs.join(", ")));
    }
    nodes.extend(extra.iter().cloned());
    fs::write(
        dir.join("xin.json"),
        format!("{{\"xin\": 1, {top}\"nodes\": {{{}}}}}", nodes.join(",\n")),
    )
    .unwrap();
}

#[test]
fn checks_find_what_differs_and_remember_what_was_reproduced() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("det/s1", &[("r", "r1")], "cat $in_r $in_r > f", ""),
            ("det/s2", &[("r", "r2")], "cat $in_r $in_r > f", ""),
            ("det/s3", &[("r", "r3")], "cat $in_r $in_r > f", ""),
            // Slower than the `det` jobs, so the order below doesn't hang on a few ms.
            (
                "rand",
                &[],
                "sleep 0.3; head -c 8 /dev/urandom | od -x > noise",
                "",
            ),
            ("after", &[("x", "rand")], "cat $in_x/noise > f", ""),
            ("cores", &[], "nproc > n", r#"{"resources": {"cpus": 2}}"#),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    // Nothing run again yet: all unchecked.
    let o = xin(dir, &["check", "report"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("6 jobs not run again yet"), "{out}");

    // One per group first: the three `det` jobs are one group, so one of them comes before
    // the other two. Among the groups' first jobs the cheapest goes first (the build's wall
    // times): `det` before the slower `rand`. With one CPU the order is the order they run in.
    let o = xin(dir, &["check", "-j", "1", "--skip", "cores"]);
    let out = text(&o);
    assert!(!o.status.success(), "rand differs: {out}");
    assert!(out.contains("1 skipped by --skip"), "{out}");
    let det: Vec<usize> = ["det/s1", "det/s2", "det/s3"]
        .iter()
        .map(|j| out.find(&format!("same      {j}")).expect(j))
        .collect();
    let rand = out.find("DIFFERS   rand").expect("rand differs");
    assert!(
        det.iter().filter(|&&d| d < rand).count() == 1,
        "one det job before rand, the rest after: {out}"
    );
    assert!(
        out.contains("files: \"xin job diff 'rand' --conflict\""),
        "{out}"
    );
    // What uses a job that differs isn't checked: fixing that changes its recipe.
    assert!(
        out.contains("skipped   after: its input rand is conflicted"),
        "{out}"
    );
    assert!(out.contains("3 same, 1 differ, 1 skipped"), "{out}");

    // The evidence stays: reproduced jobs aren't run again, a known difference is said at once.
    let o = xin(dir, &["check", "--skip", "cores"]);
    let out = text(&o);
    assert!(
        out.contains("checking 0 jobs")
            && out.contains("3 jobs already reproduced, 1 job known to differ"),
        "{out}"
    );
    assert!(
        out.contains("DIFFERS   rand  known")
            && out.contains("unchecked after: its input rand differs"),
        "{out}"
    );

    // Named on its own, what uses a job that differs still isn't checked.
    let o = xin(dir, &["check", "after"]);
    let out = text(&o);
    assert!(
        out.contains("unchecked after: its input rand differs") && !out.contains("rand  known"),
        "{out}"
    );

    // More runs on request; --per-group limits them.
    let o = xin(dir, &["check", "--times", "2", "--per-group", "1", "det/*"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("checking 1 job") && out.contains("2 left out by --per-group"),
        "{out}"
    );

    // A result that depends on the CPU count.
    let o = xin(dir, &["check", "--vary-cores", "cores"]);
    let out = text(&o);
    assert!(
        !o.status.success() && out.contains("DIFFERS   cores") && out.contains("1 cpu (vs 2)"),
        "{out}"
    );

    // The report, by group, and as JSON.
    let o = xin(dir, &["check", "report"]);
    let out = text(&o);
    assert!(!o.status.success(), "jobs differ: {out}");
    assert!(
        out.contains("2 jobs differ:")
            && out.contains("rand  1 run gave its result, 1 other outputs"),
        "{out}"
    );
    assert!(out.contains("last check: "), "{out}");
    let o = xin(dir, &["check", "report", "--json", "det/*"]);
    let out = text(&o);
    assert_eq!(out.matches("\"state\": \"reproduced\"").count(), 3, "{out}");
    assert_eq!(
        out.matches("\"runs\": 3").count(),
        1,
        "the one --times 2 ran again: {out}"
    );

    // Which files differ.
    let o = xin(dir, &["job", "diff", "rand", "--conflict"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("rand: 2 results from 2 runs (one recipe, ih_")
            && out.contains("run 1   accepted")
            && out.contains("\nA vs B:\n")
            && out.contains("differs: noise")
            && out.contains("compare: "),
        "{out}"
    );
    // A pair by run number: the same.
    let o = xin(dir, &["job", "diff", "rand", "--conflict", "1", "2"]);
    assert!(text(&o).contains("\nA vs B:\n"), "{}", text(&o));
    let o = xin(dir, &["job", "diff", "rand", "--conflict", "C"]);
    assert!(
        !o.status.success() && text(&o).contains("C: not a result: a letter (A to B)"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["job", "diff", "det/s1", "--conflict"]);
    assert!(
        text(&o).contains("no run gave other outputs (") && text(&o).contains("; reproduced)"),
        "{}",
        text(&o)
    );
    // Two runs of one recipe with the same outputs are no conflict; one run is no pair (D-185).
    let o = xin(dir, &["job", "diff", "det/s1", "1", "2"]);
    let out = text(&o);
    assert!(
        o.status.success()
            && out.contains("the same recipe, and it gave the same outputs both times")
            && !out.contains("conflict")
            && out.contains("--- run 1  started ")
            && out.contains(" in build "),
        "{out}"
    );
    let o = xin(dir, &["job", "diff", "rand", "1", "2"]);
    assert!(text(&o).contains("their outputs conflict"), "{}", text(&o));
    let o = xin(dir, &["job", "diff", "det/s1", "1", "1"]);
    assert!(
        !o.status.success() && text(&o).contains("both are run 1: nothing to compare"),
        "{}",
        text(&o)
    );

    // Each check is recorded, and its runs name it.
    let sessions: Vec<_> = fs::read_dir(dir.join(".xin/store/refs/checks"))
        .unwrap()
        .collect();
    assert_eq!(sessions.len(), 3, "the checks that ran jobs");
    assert!(
        !dir.join(".xin").read_dir().unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".lock")),
        "no lock left"
    );
    Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(dir)
        .status()
        .unwrap();
}

#[test]
fn a_check_keeps_to_its_budget_and_builds_nothing_new() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("slow/s1", &[("r", "r1")], "sleep 0.5; cat $in_r > f", ""),
            ("slow/s2", &[("r", "r2")], "sleep 0.5; cat $in_r > f", ""),
            ("quick", &[("r", "r3")], "cat $in_r > f", ""),
            (
                "sum",
                &[("a", "slow/s1"), ("b", "slow/s2"), ("c", "quick")],
                "cat $in_a/f $in_b/f $in_c/f > f",
                "",
            ),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    // One CPU and less time than a job takes: the first job runs, the second doesn't start.
    let o = xin(dir, &["check", "-j", "1", "--budget", "400ms", "slow/*"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("1 same, 0 differ, 1 unchecked")
            && out.contains("the time budget (--budget) was used up"),
        "{out}"
    );
    // Next time it goes on where it stopped.
    let o = xin(dir, &["check", "slow/*"]);
    let out = text(&o);
    assert!(
        out.contains("checking 1 job") && out.contains("1 job already reproduced"),
        "{out}"
    );

    // A forgotten input is rebuilt (and compared) for the job that needs it.
    let o = xin(dir, &["store", "forget", "quick"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["check", "sum"]);
    let out = text(&o);
    assert!(o.status.success() && out.contains("same      sum"), "{out}");

    // The inputs changed since the build: nothing is checked, nothing new is built.
    fs::write(dir.join("r2"), "changed").unwrap();
    let o = xin(dir, &["check", "--times", "3", "slow/s2"]);
    let out = text(&o);
    assert!(
        out.contains("skipped   slow/s2: not checked: its recipe isn't the one checked"),
        "{out}"
    );
    assert!(!out.contains("built     slow/s2"), "{out}");
    Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(dir)
        .status()
        .unwrap();
}

#[test]
fn a_later_round_leaves_the_inputs_it_needs_as_checked() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("a", &[("r", "r1")], "cat $in_r > f", ""),
            ("b", &[("a", "a")], "cat $in_a/f > f", ""),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    // A target is checked without what it needs.
    let o = xin(dir, &["check", "b"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("1 same, 0 differ;"), "{out}");
    let o = xin(dir, &["check", "report", "b"]);
    let out = text(&o);
    assert!(out.contains(": 1 job"), "{out}");
    let o = xin(dir, &["check", "report", "--deps", "b"]);
    let out = text(&o);
    assert!(out.contains(": 2 jobs"), "{out}");

    // With --deps, `a` needs one more run, `b` two: in round 2, `a` is only `b`'s input (a
    // cache hit), and stays checked.
    let o = xin(dir, &["check", "--deps", "--times", "2", "b"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("--- round 2: 1 job again"), "{out}");
    assert!(out.contains("2 same, 0 differ;"), "{out}");
    assert!(!out.contains("unchecked"), "{out}");
    Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(dir)
        .status()
        .unwrap();
}

#[test]
fn checks_cover_placed_jobs_and_on_request_fetches_and_netbuilds() {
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
    let served = tmp.path().join("served");
    fs::write(&served, "version 1").unwrap();
    project_with(
        dir,
        &[
            ("lab/det", &[("r", "r1")], "cat $in_r > f", r#"{"store": "lab"}"#),
            ("lab/rand", &[], "head -c 8 /dev/urandom | od -x > noise", r#"{"store": "lab"}"#),
            ("here", &[("s", "src")], "cat $in_s > f", ""),
        ],
        &[
            format!(r#""src": {{"kind": "fetch", "drv": {{"url": "file://{}"}}}}"#, served.display()),
            r#""net": {"kind": "netbuild", "drv": {"base": "base", "script": "head -c 8 /dev/urandom | od -x > noise"}}"#.to_owned(),
        ],
        &format!(r#""stores": [{{"name": "lab", "path": "{}"}}], "#, lab.display()),
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    // `xin job show` of a placed build: the store's name and path, the output in it.
    let o = xin(dir, &["job", "show", "lab/det"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let lab_line = format!("store    lab  {}", lab.display());
    assert!(out.lines().any(|l| l == lab_line), "{out}");
    let at = format!("{}/o/", lab.display());
    assert!(
        out.lines()
            .any(|l| l.starts_with("outputs  ") && l.contains(&at) && !l.contains("not in")),
        "{out}"
    );

    // By default: builds, placed ones too (compared with the claim in their store); not
    // fetches and netbuilds.
    let o = xin(dir, &["check"]);
    let out = text(&o);
    assert!(
        out.contains("1 fetch left out (--include fetches)")
            && out.contains("1 netbuild left out (--include netbuilds)"),
        "{out}"
    );
    assert!(
        out.contains("same      lab/det")
            && out.contains("DIFFERS   lab/rand")
            && out.contains("same      here"),
        "{out}"
    );
    let o = xin(dir, &["job", "diff", "lab/rand", "--conflict"]);
    assert!(text(&o).contains("differs: noise"), "{}", text(&o));

    // Asked for: the source served other content than the pin, the netbuild gave other
    // output. Neither is a conflict: the pins stay.
    fs::write(&served, "version 2").unwrap();
    let o = xin(
        dir,
        &[
            "check",
            "--include",
            "fetches,netbuilds",
            "--exclude",
            "builds",
        ],
    );
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(
        out.contains("build job left out (--include builds)")
            || out.contains("build jobs left out (--include builds)"),
        "{out}"
    );
    assert!(
        out.contains("DIFFERS   src  the network gave other content: pinned sha256"),
        "{out}"
    );
    assert!(
        out.contains("DIFFERS   net  the network gave other content: pinned out"),
        "{out}"
    );
    let o = xin(dir, &["job", "diff", "src", "--conflict"]);
    assert!(
        text(&o).contains("served content with hash"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["job", "diff", "net", "--conflict"]);
    assert!(text(&o).contains("differs: noise"), "{}", text(&o));
    let o = xin(dir, &["check", "report", "--include", "fetches,netbuilds"]);
    let out = text(&o);
    assert!(out.contains("3 jobs differ:"), "{out}");
    // The pinned content is still what the project builds with (`lab/rand` is blocked).
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(
        out.contains("cached    src") && out.contains("(in store") && out.contains("cached    net"),
        "{out}"
    );
    let o = xin(dir, &["check", "--exclude", "placed"]);
    let out = text(&o);
    assert!(
        out.contains("2 jobs in other stores left out (--include placed)"),
        "{out}"
    );
    Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(tmp.path())
        .status()
        .unwrap();
}

/// The one way around a job that can't be made deterministic: keep one result, as data. Its
/// outputs, ingested, are the same object, so what uses them keeps its results.
#[test]
fn a_kept_result_ingested_replaces_a_nondeterministic_job() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let jobs: &[Job] = &[("after", &[("x", "rand")], "cat $in_x/noise > f", "")];
    let rand = r#""rand": {"kind": "build", "drv": {"base": "base", "inputs": {}, "script": "head -c 8 /dev/urandom | od -x > noise"}}"#;
    project_with(dir, jobs, &[rand.to_owned()], "");
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    // Keep one result: copy it out of the store.
    let o = xin(dir, &["snapshot", "link", "--jobs", "HEAD", "all-jobs"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = Command::new("cp")
        .arg("-rL")
        .arg(dir.join("all-jobs/rand/out"))
        .arg(dir.join("kept-rand"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    let before = fs::read_to_string(dir.join("results/after/f")).unwrap();
    let o = xin(dir, &["check"]);
    assert!(text(&o).contains("DIFFERS   rand"), "{}", text(&o));
    // The conflict blocks what uses it.
    let o = xin(dir, &["build"]);
    assert!(
        !o.status.success() && text(&o).contains("BLOCKED   rand"),
        "{}",
        text(&o)
    );

    // Make the kept result an ingest.
    let ingest = r#""rand": {"kind": "ingest", "drv": {"path": "kept-rand"}}"#;
    project_with(dir, jobs, &[ingest.to_owned()], "");
    let o = xin(dir, &["build"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    // The same object as the kept result: `after`'s recipe is unchanged, so its result stays.
    assert!(
        !out.contains("built     after"),
        "after is not run again: {out}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("results/after/f")).unwrap(),
        before
    );
    // Nothing left that differs: the ingest isn't a job to check, `after` is reproducible.
    let o = xin(dir, &["check"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("same      after"),
        "{out}"
    );
    Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(dir)
        .status()
        .unwrap();
}

/// Ingests and references are checked on request (D-144): their data is read again, every
/// time, and compared with what the build read. A difference is no conflict: put the data
/// back, and it is the same again.
#[test]
fn checks_read_ingested_and_referenced_data_again_on_request() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir_all(dir.join("big")).unwrap();
    fs::write(dir.join("big/a"), "a").unwrap();
    fs::write(dir.join("big/b"), "b").unwrap();
    project_with(
        dir,
        &[(
            "use",
            &[("r", "r1"), ("big", "big")],
            "cat $in_r $in_big/a > f",
            "",
        )],
        &[r#""big": {"kind": "reference", "drv": {"path": "big"}}"#.to_owned()],
        "",
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    // Not by default.
    let o = xin(dir, &["check"]);
    let out = text(&o);
    assert!(!out.contains("same      r1"), "{out}");

    let o = xin(dir, &["check", "--include", "ingests,references"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("same      r1") && out.contains("same      big"),
        "{out}"
    );

    // Every time: a reference whose data changed differs, though it was the same before.
    fs::write(dir.join("big/b"), "changed").unwrap();
    let o = xin(dir, &["check", "--include", "ingests,references"]);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    assert!(
        out.contains("DIFFERS   big  its data isn't what the build read"),
        "{out}"
    );
    assert!(out.contains("same      r1"), "{out}");
    let o = xin(dir, &["job", "diff", "big", "--conflict"]);
    let out = text(&o);
    assert!(out.contains("differs: b  (1 B vs 7 B)"), "{out}");
    let o = xin(dir, &["check", "report", "--include", "references"]);
    assert!(text(&o).contains("1 job differs:"), "{}", text(&o));

    // Put back: the same again.
    fs::write(dir.join("big/b"), "b").unwrap();
    let o = xin(
        dir,
        &["check", "--include", "references", "--exclude", "builds"],
    );
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("same      big"), "{out}");
}

#[test]
fn job_diff_shows_how_a_job_changed() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let jobs = |script: &str| {
        project(
            dir,
            &[
                ("a", &[("r", "r1")], script, ""),
                ("b", &[("a", "a")], "cat $in_a/f > g", ""),
            ],
        )
    };
    jobs("cat $in_r > f");
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["job", "diff", "b"]);
    let out = text(&o);
    assert!(
        o.status.success() && out.contains("all its successful runs (1) had the same recipe"),
        "{out}"
    );

    let o = xin(dir, &["job", "diff", "b", "1"]);
    assert!(
        !o.status.success() && text(&o).contains("run 1 is b's latest successful run"),
        "{}",
        text(&o)
    );

    // New data upstream: `a` reads other content, `b` uses an `a` with a new recipe.
    fs::write(dir.join("r1"), "uno, dos").unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["job", "diff", "a"]);
    let out = text(&o);
    assert!(
        out.contains("--- run 1 ")
            && out.contains("+++ run 2 ")
            && out.contains("  the node is the same\n  input r1: new content")
            && out.contains("differs: f  (3 B vs 8 B)")
            && out.contains("compare: \"diff "),
        "{out}"
    );
    let o = xin(dir, &["job", "diff", "b"]);
    let out = text(&o);
    assert!(
        out.contains("input a: a new recipe    \"xin job diff 'a'\"") && out.contains("differs: g"),
        "{out}"
    );
    let o = xin(dir, &["job", "diff", "r1"]);
    let out = text(&o);
    assert!(
        out.contains("the same node: the data it names changed")
            && out.contains("differs: (the output itself)  (3 B vs 8 B)"),
        "{out}"
    );

    // A new script: the field that changed; run numbers pick the sides.
    jobs("cat $in_r $in_r > f");
    fs::write(dir.join("r1"), "uno, dos").unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["job", "diff", "a"]);
    let out = text(&o);
    assert!(
        out.contains("--- run 2 ")
            && out.contains("+++ run 3 ")
            && out
                .contains("  drv.script: \"cat $in_r > f\"\n            → \"cat $in_r $in_r > f\"")
            && !out.contains("input r1"),
        "{out}"
    );
    let o = xin(dir, &["job", "diff", "a", "1"]);
    let out = text(&o);
    assert!(
        out.contains("--- run 1 ") && out.contains("input r1: new content"),
        "{out}"
    );
    // Builds (D-186): the result the job had there, by HEAD~n, a hash prefix or a bookmark.
    let diff = |args: &[&str]| {
        let o = xin(dir, &[&["job", "diff"], args].concat());
        (o.status.success(), text(&o))
    };
    let (ok, out) = diff(&["a", "HEAD~2", "HEAD~1"]);
    assert!(
        ok && out.contains("--- build ")
            && out.contains(" UTC, built (run 1, started ")
            && out.contains(" UTC, built (run 2, started ")
            && out.contains("input r1: new content    \"xin job diff 'r1' "),
        "{out}"
    );
    // One: against the latest. A run and a build mix.
    let (ok, out) = diff(&["a", "HEAD~1"]);
    assert!(
        ok && out.contains("built (run 3, started ") && out.contains("  drv.script: "),
        "{out}"
    );
    let (ok, out) = diff(&["a", "2", "HEAD"]);
    assert!(
        ok && out.contains("--- run 2 ") && out.contains("+++ build "),
        "{out}"
    );
    // A source's content in two builds.
    let (ok, out) = diff(&["r1", "HEAD~2", "HEAD"]);
    assert!(ok && out.contains("(3 B vs 8 B)"), "{out}");
    let (ok, out) = diff(&["r1", "HEAD~1", "HEAD"]);
    assert!(ok && out.contains("\nthe same content\n"), "{out}");
    let (ok, out) = diff(&["r1", "1"]);
    assert!(!ok && out.contains("there are no runs to name"), "{out}");
    let (ok, out) = diff(&["a", "HEAD"]);
    assert!(
        !ok && out.contains("is the latest with a result of a: nothing to compare"),
        "{out}"
    );
    let (ok, out) = diff(&["a", "3"]);
    assert!(
        !ok && out.contains("run 3 is a's latest successful run")
            && out.contains("Its other successful runs: 1, 2 (see `xin job log 'a' --list`)"),
        "{out}"
    );
    let (ok, out) = diff(&["a", "2", "2"]);
    assert!(!ok && out.contains("both are run 2: "), "{out}");
    let (ok, out) = diff(&["a", "9"]);
    assert!(!ok && out.contains("a has no run 9 (it has 3"), "{out}");
    // Cached: the run that made it, and the same result. Failed: nothing to compare.
    let o = xin(dir, &["snapshot", "bookmark", "good"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let (ok, out) = diff(&["a", "good", "HEAD"]);
    assert!(
        ok && out.contains(" UTC, cached (run 3, started ")
            && out.contains("the same recipe and the same result"),
        "{out}"
    );
    jobs("exit 1");
    assert!(!xin(dir, &["build"]).status.success());
    let (ok, out) = diff(&["a", "good", "HEAD"]);
    assert!(
        !ok && out.contains("a has no result in build ") && out.contains(" (failed: "),
        "{out}"
    );

    let o = xin(dir, &["job", "diff", "a", "x"]);
    assert!(
        !o.status.success() && text(&o).contains("x: not a run number"),
        "{}",
        text(&o)
    );
    Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(dir)
        .status()
        .unwrap();
}

/// D-93: a job that differs sends the rest of its group to the end, and what was never built is
/// not built by a check, also as an input of a job to check.
#[test]
fn a_check_leaves_what_likely_differs_for_last_and_builds_no_new_input() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let noise = "cat $in_r > f; head -c 8 /dev/urandom | od -x >> f";
    // The `det` jobs are slower, so that a `rand` one is checked first.
    let det = "sleep 0.2; cat $in_r > f";
    project(
        dir,
        &[
            ("rand/s1", &[("r", "r1")], noise, ""),
            ("rand/s2", &[("r", "r2")], noise, ""),
            ("rand/s3", &[("r", "r3")], noise, ""),
            ("det/s1", &[("r", "r1")], det, ""),
            ("det/s2", &[("r", "r2")], det, ""),
            ("det/s3", &[("r", "r3")], det, ""),
            ("sum", &[("d", "det/s1")], "cat $in_d/f > f", ""),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));

    let o = xin(dir, &["check", "-j", "1", "rand/*", "det/*"]);
    let out = text(&o);
    assert!(out.contains("3 same, 3 differ"), "{out}");
    let found = |what: &str| -> Vec<usize> { out.match_indices(what).map(|(i, _)| i).collect() };
    let (rand, det) = (found("DIFFERS   rand/s"), found("same      det/s"));
    assert!(
        rand.len() == 3 && det.len() == 3 && rand[0] < det[0] && det[2] < rand[1],
        "one rand job, the det jobs, the other rand jobs: {out}"
    );

    fs::write(dir.join("r1"), "changed").unwrap();
    let built = || -> usize {
        let runs = fs::read_dir(dir.join(".xin/store/r")).unwrap();
        runs.map(|sh| fs::read_dir(sh.unwrap().path()).unwrap().count())
            .sum()
    };
    let before = built();
    let o = xin(dir, &["check", "sum"]);
    let out = text(&o);
    assert!(out.contains("skipped   sum"), "{out}");
    assert_eq!(built(), before, "{out}");
}

/// What a check says: only the notes that apply, the summary with what each kind of difference
/// means, the exit status; what it records; and the report's table.
#[test]
fn a_check_says_what_applies_and_nothing_else() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let noise = "head -c 8 /dev/urandom | od -x > noise";
    let one = r#"{"resources": {"cpus": 1}}"#;
    project(
        dir,
        &[
            ("g/a", &[("r", "r1")], "cat $in_r > f", one),
            ("g/b", &[("r", "r2")], "cat $in_r > f", one),
            ("rand", &[], noise, one),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    // Of the output: its lines but for the jobs' own (`same …`), without what varies.
    let said = |args: &[&str]| {
        let o = xin(dir, args);
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        let mut lines = Vec::new();
        for l in out.lines() {
            if l.starts_with("---") || (l.starts_with("    ") && !l.starts_with("     ")) {
                let l = l.split("; session ").next().unwrap();
                match l.split_once(" of snapshot ") {
                    Some((a, b)) => lines.push(format!("{a} {}", &b[10..])),
                    None => lines.push(l.to_owned()),
                }
            }
        }
        (o.status.code(), lines, out)
    };

    // One CPU can't be varied to two.
    let o = xin(dir, &["check", "-j", "1", "--vary-cores", "g/a"]);
    assert!(
        !o.status.success() && text(&o).contains("this check may use only 1 (-j)"),
        "{}",
        text(&o)
    );
    // Without --vary-cores, -j 1 is fine. All the same: no notes, no hints.
    let (code, lines, out) = said(&["check", "-j", "1", "g/a"]);
    assert_eq!(
        lines,
        [
            "--- checking 1 job no time limit",
            "--- check done: 1 same, 0 differ"
        ],
        "{out}"
    );
    assert_eq!(code, Some(0));
    assert!(out.contains("; session "), "{out}");

    // One reproduced, one left out, one skipped.
    let (code, lines, out) = said(&["check", "--per-group", "0", "--skip", "g/b"]);
    assert_eq!(
        lines,
        [
            "--- checking 0 jobs no time limit (1 job already reproduced, 1 left out by --per-group, 1 skipped by --skip, 3 ingests left out (--include ingests))",
            "--- check done: 0 same, 0 differ, 1 reproduced before"
        ],
        "{out}"
    );
    assert_eq!(code, Some(0));
    // Nothing ran: no session.
    assert!(!out.contains("session"), "{out}");

    // A build that differs, and what that means; `--cold` changes nothing here.
    let blocks = "    a job that differs blocks the jobs that use it";
    let (code, lines, out) = said(&["check", "--cold", "rand", "g/b"]);
    assert_eq!(lines[0], "--- checking 2 jobs no time limit", "{out}");
    assert_eq!(lines[1], "--- check done: 1 same, 1 differ", "{out}");
    assert!(lines[2].starts_with(blocks) && lines.len() == 3, "{out}");
    assert_eq!(code, Some(1));
    assert!(out.contains("none of them has a prelude: --cold"), "{out}");
    // Known already: still a failure, and nothing is said of `--cold` when nothing runs.
    let (code, lines, out) = said(&["check", "--cold", "rand"]);
    assert_eq!(
        lines[..2],
        [
            "--- checking 0 jobs no time limit (1 job known to differ)",
            "--- check done: 0 same, 1 differ"
        ],
        "{out}"
    );
    assert!(lines[2].starts_with(blocks) && lines.len() == 3, "{out}");
    assert_eq!(code, Some(1));
    assert!(!out.contains("prelude"), "{out}");

    // An ingest that differs is another matter than a build.
    fs::write(dir.join("r1"), "changed").unwrap();
    let ingests = ["check", "--include", "ingests", "--exclude", "builds"];
    let (code, lines, out) = said(&[&ingests[..], &["r1", "r2"]].concat());
    assert_eq!(lines[1], "--- check done: 1 same, 1 differ", "{out}");
    assert!(
        lines[2].starts_with("    an ingest or reference that differs holds other data")
            && lines.len() == 3,
        "{out}"
    );
    assert_eq!(code, Some(1));
    fs::write(dir.join("r1"), "one").unwrap();

    // The records: a session of its own each, with what differed and how.
    let mut sessions: Vec<_> = fs::read_dir(dir.join(".xin/store/refs/checks"))
        .unwrap()
        .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    assert_eq!(sessions.len(), 3);
    sessions.retain(|s| s.contains("\"rand\""));
    assert_eq!(sessions.len(), 1);
    assert!(
        sessions[0].contains("\"outcome\": \"differs\"")
            && sessions[0].contains("\"before\": {")
            && sessions[0].contains("\"outputs\": {"),
        "{}",
        sessions[0]
    );

    // The report: counts by state, a dash for none.
    let row = |out: &str, group: &str| -> Vec<String> {
        let l = out.lines().find(|l| l.starts_with(group));
        l.unwrap_or_else(|| panic!("{out}"))
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    };
    let (code, _, out) = said(&["check", "report"]);
    assert_eq!(code, Some(1));
    assert_eq!(row(&out, "g/")[1..], ["2", "2", "-", "-", "-"], "{out}");
    assert_eq!(row(&out, "*~")[1..], ["1", "-", "-", "1", "-"], "{out}");
    assert!(
        out.contains("1 job differs:") && !out.contains("not run again yet"),
        "{out}"
    );
    // The last check, of two ingests, went to its end.
    let last = out.lines().find(|l| l.starts_with("last check: "));
    let last = last.unwrap_or_else(|| panic!("{out}"));
    assert!(
        last.contains(" UTC, 2 jobs (session ") && !last.contains("interrupted"),
        "{last}"
    );
    let (code, _, out) = said(&["check", "report", "g/*"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(
        !out.contains("differ:") && !out.contains("differs:"),
        "{out}"
    );
}

/// Two jobs that fail when checked: the record says why, the summary counts them, and one the
/// budget left out is unchecked, not failed.
#[test]
fn a_failed_check_is_no_difference() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    // Fails with another number of CPUs than two.
    let script = "test $(nproc) = 2 && nproc > n";
    let two = r#"{"resources": {"cpus": 2}}"#;
    let one = r#"{"resources": {"cpus": 1}}"#;
    project(
        dir,
        &[
            ("j", &[], script, two),
            ("k1", &[], "sleep 0.5; echo 1 > f", one),
            ("k2", &[], "sleep 0.5; echo 2 > f", one),
        ],
    );
    let bin = dir.join("base/bin");
    for a in ["test", "echo"] {
        let _ = fs_err::os::unix::fs::symlink("busybox", bin.join(a));
    }
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["check", "--vary-cores", "j"]);
    let out = text(&o);
    assert_eq!(o.status.code(), Some(1), "{out}");
    assert!(
        out.contains("a failed run says nothing about reproducibility")
            && out.contains("--- check done: 0 same, 0 differ, 1 failed; session"),
        "{out}"
    );
    let record = |args: &[&str]| {
        let o = xin(dir, args);
        let out = text(&o);
        let id = out
            .split("; session ")
            .nth(1)
            .unwrap_or_else(|| panic!("{out}"));
        let id = id.split_whitespace().next().unwrap().to_owned();
        let mut all = fs::read_dir(dir.join(".xin/store/refs/checks"))
            .unwrap()
            .map(|e| fs::read_to_string(e.unwrap().path()).unwrap());
        (out, all.find(|s| s.contains(&id)).unwrap())
    };
    // One at a time, longer than the budget each: the second never starts.
    let (out, rec) = record(&["check", "-j", "1", "--budget", "100ms", "k1", "k2"]);
    assert!(
        out.contains(" same, 0 differ, ") && out.contains(" unchecked; session"),
        "{out}"
    );
    assert!(
        rec.contains("\"outcome\": \"unchecked\"")
            && rec.contains("\"why\": \"the time budget (--budget) was used up\""),
        "{rec}"
    );
}

/// The end of a check counts each outcome, and says only what applies to those that differ;
/// the report counts the same by group.
#[test]
fn a_check_and_its_report_count_the_same() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let served = dir.join("served");
    fs::write(&served, "version 1").unwrap();
    let net = |id: &str| {
        format!(
            r#""{id}": {{"kind": "fetch", "drv": {{"url": "file://{}"}}}}"#,
            served.display()
        )
    };
    project_with(
        dir,
        &[
            ("det", &[("r", "r1")], "cat $in_r > f", ""),
            ("late", &[("r", "r2")], "cat $in_r > f", ""),
            ("one", &[], "nproc > /dev/null; echo > f", ""),
        ],
        &[net("net")],
        "",
    );
    let run = |args: &[&str]| {
        let o = xin(dir, args);
        (o.status.success(), text(&o))
    };
    // The line that ends a check, and its session.
    let end = |out: &str| -> (String, String) {
        let line = out
            .lines()
            .find_map(|l| l.strip_prefix("--- check done: "))
            .unwrap_or_else(|| panic!("{out}"));
        let (counts, session) = line.split_once("; session ").unwrap_or((line, ""));
        (counts.to_owned(), session.to_owned())
    };
    let row = |out: &str, group: &str| -> Vec<String> {
        out.lines()
            .map(|l| l.split('\t').map(str::to_owned).collect::<Vec<_>>())
            .find(|r| r[0] == group)
            .unwrap_or_else(|| panic!("no {group}: {out}"))
    };
    assert!(run(&["build"]).0);

    let (ok, first) = run(&["check", "det"]);
    assert!(ok && !first.contains("round"), "{first}");
    let (ok, again) = run(&["check", "--times", "2", "late"]);
    assert!(
        ok && again.matches("--- round ").count() == 1
            && again.contains("--- round 2: 1 job again\n"),
        "{again}"
    );
    let (first, again) = (end(&first), end(&again));
    assert_eq!(first.0, "1 same, 0 differ");
    assert_eq!(again.0, "1 same, 0 differ");
    assert_eq!(first.1.len(), 16);
    assert_ne!(first.1, again.1);
    let (ok, out) = run(&["check", "det"]);
    assert!(ok, "{out}");
    assert_eq!(
        end(&out),
        ("0 same, 0 differ, 1 reproduced before".into(), "".into())
    );

    // A job that had one CPU needs two for another number.
    let (ok, out) = run(&["check", "--vary-cores", "-j", "1", "one"]);
    assert!(!ok && out.contains("may use only 1 (-j)"), "{out}");
    let (ok, out) = run(&["check", "--vary-cores", "-j", "2", "one"]);
    assert!(ok, "{out}");

    let kinds = ["--include", "builds,fetches"];
    let (ok, _) = run(&[&["check", "report", "--json"][..], &kinds].concat());
    assert!(ok);
    fs::write(&served, "version 2").unwrap();
    let (ok, out) = run(&[&["check"][..], &kinds].concat());
    assert!(!ok, "{out}");
    assert_eq!(end(&out).0, "0 same, 1 differ, 3 reproduced before");
    assert!(
        out.contains("a netbuild or fetch that differs keeps its pin")
            && !out.contains("a job that differs blocks")
            && !out.contains("an ingest or reference that differs"),
        "{out}"
    );
    // Known now, and counted.
    let (ok, out) = run(&[&["check"][..], &kinds].concat());
    assert!(!ok, "{out}");
    assert_eq!(end(&out).0, "0 same, 1 differ, 3 reproduced before");

    let (ok, _) = run(&[&["check", "report", "--json"][..], &kinds].concat());
    assert!(!ok);
    let (ok, out) = run(&[&["check", "report"][..], &kinds].concat());
    assert!(!ok && out.contains("\n1 job differs:\n"), "{out}");
    let head = row(&out, "GROUP");
    assert_eq!(
        head[1..],
        ["JOBS", "REPRODUCED", "UNCHECKED", "DIFFER", "NO RESULT"]
    );
    let sum = |i: usize| -> usize {
        out.lines()
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .filter(|r| r.len() == 6 && r[0] != "GROUP")
            .map(|r| r[i].parse::<usize>().unwrap_or(0))
            .sum()
    };
    assert_eq!([1, 2, 3, 4, 5].map(sum), [4, 3, 0, 1, 0], "{out}");
}

/// A result copied to another store was not reproduced by that: it is still to be checked.
#[test]
fn a_copied_result_is_not_reproduced() {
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
    ok(&["store", "init", "../lab"]);
    let graph = |meta: &str| {
        project_with(
            &dir,
            &[("j", &[("r", "r1")], "cat $in_r > f", meta)],
            &[],
            r#""stores": [{"name": "lab", "path": "../lab"}], "#,
        );
    };
    graph("");
    ok(&["build"]);
    graph(r#"{"store": "lab"}"#);
    ok(&["store", "locations", "makeitso"]);
    let list = ok(&["job", "log", "j", "--list"]);
    assert!(list.contains("copied to lab"), "{list}");

    let out = ok(&["check", "report", "--json"]);
    assert!(
        out.contains("\"state\": \"unchecked\"") && out.contains("\"runs\": 1"),
        "{out}"
    );
    let out = ok(&["check"]);
    assert!(
        out.contains("same      j") && out.contains("--- check done: 1 same, 0 differ;"),
        "{out}"
    );
    let out = ok(&["check", "report", "--json"]);
    assert!(out.contains("\"state\": \"reproduced\""), "{out}");
}

/// `xin job show` says when a job ran, not when its result was copied to another store.
#[test]
fn a_copy_is_not_the_latest_run() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    fs::create_dir(&dir).unwrap();
    let served = tmp.path().join("served");
    fs::write(&served, "version 1").unwrap();
    let ok = |args: &[&str]| {
        let o = xin(&dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    // What `job show` says of the latest run, and where a fetch came from.
    let ran = |job: &str| -> Vec<String> {
        ok(&["job", "show", job])
            .lines()
            .filter(|l| ["ran ", "used ", "from "].iter().any(|h| l.starts_with(h)))
            .map(str::to_owned)
            .collect()
    };
    ok(&["store", "init", "../lab"]);
    let graph = |meta: &str| {
        let fetch = format!(
            r#""src": {{"kind": "fetch", "drv": {{"url": "file://{}"}}, "meta": {}}}"#,
            served.display(),
            if meta.is_empty() { "{}" } else { meta }
        );
        project_with(
            &dir,
            &[("j", &[("r", "r1")], "cat $in_r > f", meta)],
            &[fetch],
            r#""stores": [{"name": "lab", "path": "../lab"}], "#,
        );
    };
    graph("");
    ok(&["build"]);
    let before = (ran("j"), ran("src"));
    assert_eq!((before.0.len(), before.1.len()), (2, 2), "{before:?}");
    graph(r#"{"store": "lab"}"#);
    ok(&["store", "locations", "makeitso"]);

    // The number is the one `xin job log --list` gives it, the copy after it.
    let of_two = |lines: &[String]| -> Vec<String> {
        lines
            .iter()
            .map(|l| l.replace("(run 1 of 1)", "(run 1 of 2)"))
            .collect()
    };
    assert_eq!(ran("j"), of_two(&before.0));
    assert_eq!(ran("src"), of_two(&before.1));
    for job in ["j", "src"] {
        let out = ok(&["job", "show", job, "--json"]);
        assert!(!out.contains("\"copy\""), "{out}");
    }
}

/// A job whose result a build found in a store the graph doesn't place it in: the check says
/// where it is, and what brings it here.
#[test]
fn a_check_says_that_a_result_is_in_another_store() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = &tmp.path().join("p");
    fs::create_dir(dir).unwrap();
    let ok = |args: &[&str]| {
        let o = xin(dir, args);
        assert!(o.status.success(), "{args:?}: {}", text(&o));
        text(&o)
    };
    ok(&["store", "init", "--shared", "../lab"]);
    let graph = |meta: &str| {
        let stores = r#""stores": [{"name": "lab", "path": "../lab"}], "#;
        project_with(
            dir,
            &[("j", &[("r", "r1")], "cat $in_r > f", meta)],
            &[],
            stores,
        );
    };
    graph(r#"{"store": "lab"}"#);
    ok(&["build"]);
    graph("");
    let out = ok(&["build"]);
    assert!(out.contains("(from store lab"), "{out}");
    let out = ok(&["check"]);
    assert!(
        out.contains(
            "unchecked j: its result is in store lab, where the graph doesn't place it (`xin store locations makeitso` puts it where it belongs)\n"
        ),
        "{out}"
    );
    ok(&["store", "locations", "makeitso"]);
    let out = ok(&["check"]);
    assert!(out.contains("same      j"), "{out}");
}

/// `--vary-cpu` (D-209): jobs run again as on an older CPU, although their results were
/// reproduced on this one; one whose result depends on the CPU differs, and `xin job diff`
/// says which CPU gave which result.
#[test]
fn a_check_on_another_cpu() {
    use xin_sandbox::cpu;
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let sees = "case $(cat /proc/cpuinfo) in *' avx2 '*) echo new;; *) echo old;; esac > f";
    project(
        dir,
        &[
            ("plain", &[("r", "r1")], "cat $in_r > f", ""),
            ("sees", &[], sees, ""),
        ],
    );
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let vary = ["check", "--vary-cpu=x86-64-v2"];
    if cpu::cpu().level <= Some(cpu::Level::V2) || !cpu::can_mask() {
        let o = xin(dir, &vary);
        assert!(!o.status.success() && text(&o).contains("--vary-cpu"));
        return;
    }
    let level = cpu::cpu().level.unwrap().as_str();

    let o = xin(dir, &["check"]);
    let out = text(&o);
    assert!(out.contains("2 same, 0 differ"), "{out}");
    // Reproduced on this CPU, not on another.
    let o = xin(dir, &vary);
    let out = text(&o);
    assert!(!o.status.success(), "{out}");
    let same = out.lines().find(|l| l.contains("same      plain"));
    assert!(same.is_some_and(|l| l.contains(", on x86-64-v2")), "{out}");
    assert!(out.contains("DIFFERS   sees"), "{out}");
    assert!(out.contains("choose their code by the CPU"), "{out}");
    let o = xin(dir, &["job", "diff", "sees", "--conflict"]);
    let out = text(&o);
    assert!(out.contains(&format!("runs 1, 2 on {level}")), "{out}");
    assert!(out.contains("run 3 on x86-64-v2"), "{out}");
    // Another CPU, by its name.
    let o = xin(dir, &["check", "--vary-cpu=nehalem", "plain"]);
    let out = text(&o);
    assert!(o.status.success() && out.contains(", on nehalem"), "{out}");
    // Now it was: what is left is the difference.
    let o = xin(dir, &vary);
    let out = text(&o);
    assert!(
        out.contains("checking 0 jobs")
            && out.contains("1 job already reproduced, 1 job known to differ"),
        "{out}"
    );
    assert!(!out.contains("choose their code by the CPU"), "{out}");
}

/// D-210: a job that names its CPU is shown it in builds, checks and `xin job enter`, and
/// `--vary-cpu` leaves it.
#[test]
fn a_job_keeps_the_cpu_it_names() {
    use xin_sandbox::cpu;
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let node = r#""named": {"kind": "build", "drv": {"base": "base", "cpu": "nehalem",
        "script": "while read l; do case $l in 'model name'*) echo $l; break;; esac; done < /proc/cpuinfo > f"}}"#;
    project_with(dir, &[], &[node.to_owned()], "");
    let o = xin(dir, &["build"]);
    if let Err(why) = cpu::Shown::Model(cpu::Model::Nehalem).check() {
        let out = text(&o);
        assert!(!o.status.success() && out.contains(&why), "{out}");
        return;
    }
    assert!(o.status.success(), "{}", text(&o));
    for args in [
        &["check"][..],
        &["check", "--times=2", "--vary-cpu=nehalem"],
        &["check", "--times=3", "--vary-cpu=nehalem"],
    ] {
        let out = text(&xin(dir, args));
        assert!(out.contains("1 same, 0 differ"), "{args:?}: {out}");
        assert!(!out.contains(", on nehalem"), "{out}");
    }
    let out = text(&xin(dir, &["job", "show", "named"]));
    assert!(
        out.lines()
            .any(|l| l.split_whitespace().eq(["cpu", "nehalem"])),
        "{out}"
    );
    let out = text(&xin(dir, &["job", "show", "--json", "named"]));
    assert!(out.contains(r#""cpu": "nehalem""#), "{out}");
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_xin"))
        .args(["job", "enter", "named"])
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        &mut c.stdin.take().unwrap(),
        b"cat f; cat /proc/cpuinfo; exit 5\n",
    )
    .unwrap();
    let o = c.wait_with_output().unwrap();
    assert_eq!(o.status.code(), Some(5));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("model name : xin: nehalem"), "{out}");
    assert!(out.contains("model name\t: xin: nehalem"), "{out}");
}
