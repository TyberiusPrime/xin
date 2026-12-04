//! End-to-end builds in the real sandbox.
//!
//! Requirements: bubblewrap, a systemd user session with cgroup delegation, and
//! `XIN_BOOTSTRAP` pointing at a static busybox (the dev shell sets it). Each test
//! re-executes itself inside `systemd-run --user --scope -p Delegate=yes`.
//! Set `XIN_SKIP_SANDBOX_TESTS=1` where none of this exists (e.g. the Nix build sandbox).

use std::collections::BTreeMap;
use fs_err as fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use xin_sandbox::*;
use xin_store::{ClaimOutcome, Id, InitOptions, Store, Value};

/// Returns true if the caller should run the test body (we are inside a scope).
fn scoped(name: &str) -> bool {
    if std::env::var_os("XIN_IN_SCOPE").is_some() {
        return true;
    }
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        eprintln!("{name}: skipped (XIN_SKIP_SANDBOX_TESTS)");
        return false;
    }
    let exe = std::env::current_exe().unwrap();
    let st = Command::new("systemd-run")
        .args(["--user", "--scope", "-p", "Delegate=yes", "-q"])
        .arg(exe)
        .args([name, "--exact", "--nocapture", "--test-threads=1"])
        .env("XIN_IN_SCOPE", "1")
        .status()
        .expect("systemd-run");
    assert!(st.success(), "{name} failed inside its scope");
    false
}

const APPLETS: &[&str] = &[
    "sh", "echo", "cat", "wc", "id", "nproc", "pwd", "ls", "ln", "head", "dd", "sleep", "od", "touch", "mkdir",
    "date", "printf", "tr", "tail", "cut", "grep",
];

struct Env {
    _tmp: tempfile::TempDir,
    store: Store,
    sup: Supervisor,
    base: Id,
}

fn env() -> Env {
    let busybox = PathBuf::from(std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP (static busybox) must be set"));
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::init(&tmp.path().join("store"), InitOptions::default()).unwrap();
    let sup = Supervisor::enter().unwrap();
    let base = ingest_busybox(&store, &busybox, APPLETS).unwrap();
    Env {
        _tmp: tmp,
        store,
        sup,
        base,
    }
}

fn sh(e: &Env, script: &str, inputs: &[(&str, Id)], outputs: &[&str]) -> BuildJob {
    BuildJob {
        base: e.base,
        argv: vec![b"/bin/sh".to_vec(), b"-ec".to_vec(), script.as_bytes().to_vec()],
        env: BTreeMap::new(),
        inputs: inputs.iter().map(|(n, id)| (n.to_string(), Input::One(*id))).collect(),
        outputs: outputs.iter().map(|s| s.to_string()).collect(),
        salt: String::new(),
    }
}

fn built(o: &Outcome) -> (&BTreeMap<String, Id>, &ClaimOutcome) {
    match &o.status {
        Status::Built { outputs, claim } => (outputs, claim),
        Status::Failed(f) => panic!("build failed: {f:?} (record {})", o.record),
    }
}

fn read_out(e: &Env, oh: &Id, file: &str) -> String {
    fs::read_to_string(e.store.object_path(oh).join(file)).unwrap()
}

fn log(e: &Env, id: &Id) -> String {
    fs::read_to_string(e.store.root().join("l").join(id.digest.sharded_path())).unwrap()
}

#[test]
fn hello_and_rebuild_is_same() {
    if !scoped("hello_and_rebuild_is_same") {
        return;
    }
    let e = env();
    let job = sh(&e, "echo hello > greeting; echo to-stderr >&2", &[], &["out"]);
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let (outs, claim) = built(&o);
    assert_eq!(claim, &ClaimOutcome::New);
    assert_eq!(read_out(&e, &outs["out"], "greeting"), "hello\n");
    assert_eq!(log(&e, &o.stderr), "to-stderr\n");
    assert_eq!(e.store.lookup(&o.ih).unwrap().unwrap().outputs, *outs);
    // The execution record is canonical and names the outputs.
    let rec = fs::read(e.store.root().join(&o.record)).unwrap();
    let Value::Object(m) = Value::decode_canonical(&rec).unwrap() else { panic!() };
    assert_eq!(m["status"], Value::str("ok"));

    let again = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    assert_eq!(again.ih, o.ih);
    assert_eq!(built(&again), (outs, &ClaimOutcome::Same));
}

#[test]
fn identity_inside_the_sandbox() {
    if !scoped("identity_inside_the_sandbox") {
        return;
    }
    let e = env();
    let job = sh(
        &e,
        "id -u > uid; id -g > gid; echo $HOME $TZ $LC_ALL $SOURCE_DATE_EPOCH > env; \
         cat /proc/net/dev | tail -n +3 | cut -d: -f1 | tr -d ' ' > netdevs; \
         date -r /xin-base/bin/busybox +%Y > base_year",
        &[],
        &["out"],
    );
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let out = built(&o).0["out"];
    assert_eq!(read_out(&e, &out, "uid"), "1000\n");
    assert_eq!(read_out(&e, &out, "gid"), "100\n");
    assert_eq!(read_out(&e, &out, "env"), "/homeless UTC C 315532800\n");
    assert_eq!(read_out(&e, &out, "netdevs"), "lo\n", "no network but loopback (D-29)");
    assert_eq!(read_out(&e, &out, "base_year"), "1980\n", "inputs carry normalized mtimes");
}

#[test]
fn inputs_are_relative_readonly_and_referenced() {
    if !scoped("inputs_are_relative_readonly_and_referenced") {
        return;
    }
    let e = env();
    let a = run_build(&e.store, &e.sup, &sh(&e, "printf 'a\\nb\\nc\\n' > lines", &[], &["out"]), &Hints::default()).unwrap();
    let data = built(&a).0["out"];

    let job = sh(
        &e,
        "wc -l < $in_data/lines > count; echo $in_data > where; ln -s $in_data/lines link; \
         if touch $in_data/sidecar.fai 2>/dev/null; then echo writable; else echo readonly; fi > ro",
        &[("data", data)],
        &["out"],
    );
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let out = built(&o).0["out"];
    assert_eq!(read_out(&e, &out, "count").trim(), "3");
    assert_eq!(read_out(&e, &out, "where"), format!("../../{}\n", data.digest.sharded_path()));
    assert_eq!(read_out(&e, &out, "ro"), "readonly\n");
    // The relative symlink works outside the sandbox too (same store).
    assert_eq!(fs::read_to_string(e.store.object_path(&out).join("link")).unwrap(), "a\nb\nc\n");
    assert_eq!(e.store.refs(&out).unwrap(), vec![data], "reference recorded (runtime closure)");
}

#[test]
fn multiple_outputs() {
    if !scoped("multiple_outputs") {
        return;
    }
    let e = env();
    let job = sh(&e, "echo table > t.tsv; echo plot > $out_plots/p.svg", &[], &["out", "plots"]);
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let outs = built(&o).0;
    assert_eq!(read_out(&e, &outs["out"], "t.tsv"), "table\n");
    assert_eq!(read_out(&e, &outs["plots"], "p.svg"), "plot\n");
}

#[test]
fn nondeterminism_is_a_conflict() {
    if !scoped("nondeterminism_is_a_conflict") {
        return;
    }
    let e = env();
    let job = sh(&e, "head -c 16 /dev/urandom | od -x > noise", &[], &["out"]);
    let first = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let canonical = built(&first).0.clone();
    let second = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    assert_eq!(built(&second).1, &ClaimOutcome::Conflict { canonical });
    assert!(e.store.lookup(&first.ih).unwrap().unwrap().conflicted);
}

#[test]
fn captured_absolute_path_fails() {
    if !scoped("captured_absolute_path_fails") {
        return;
    }
    let e = env();
    let o = run_build(&e.store, &e.sup, &sh(&e, "echo fine > ok; pwd > where", &[], &["out"]), &Hints::default()).unwrap();
    match &o.status {
        Status::Failed(Failure::Commit(msg)) => assert!(msg.contains("absolute path captured"), "{msg}"),
        other => panic!("{other:?}"),
    }
    assert!(e.store.lookup(&o.ih).unwrap().is_none(), "no realisation for a failed build");
    // The capture is reported with location and context ...
    assert_eq!(o.captures_total, 1);
    let c = &o.captures[0];
    assert_eq!((c.path.to_str().unwrap(), c.offset, c.pattern.as_str()), ("where", 0, "sandbox root"));
    assert!(c.excerpt.starts_with("/xin-") && c.excerpt.ends_with("/o/_out/out\n"), "{}", c.excerpt);
    let rec = String::from_utf8(fs::read(e.store.root().join(&o.record)).unwrap()).unwrap();
    assert!(rec.contains("\"captures\":[{\"excerpt\":"), "{rec}");
    // ... and the output is kept for inspection, writable again.
    let kept = e.store.root().join(o.failed.as_ref().unwrap()).join("out");
    assert_eq!(fs::read_to_string(kept.join("ok")).unwrap(), "fine\n");
    fs::write(kept.join("note"), "inspected").unwrap();
}

#[test]
fn failing_job() {
    if !scoped("failing_job") {
        return;
    }
    let e = env();
    let o = run_build(&e.store, &e.sup, &sh(&e, "echo oops >&2; exit 3", &[], &["out"]), &Hints::default()).unwrap();
    assert_eq!(o.status, Status::Failed(Failure::Exit(3)));
    assert_eq!(log(&e, &o.stderr), "oops\n");
    assert!(o.failed.is_some(), "failed outputs are kept for every failure");
}

#[test]
fn list_and_labelled_inputs() {
    if !scoped("list_and_labelled_inputs") {
        return;
    }
    let e = env();
    let mk = |content: &str| {
        let o = run_build(&e.store, &e.sup, &sh(&e, &format!("echo {content} > x"), &[], &["out"]), &Hints::default())
            .unwrap();
        built(&o).0["out"]
    };
    let (a, b, c) = (mk("a"), mk("b"), mk("c"));
    let mut job = sh(
        &e,
        "for f in $in_samples; do cat $f/x; done > list; for f in $in_lab; do cat $f/x; done > lab; \
         echo $in_lab_labels > labels; cat $XIN_INPUTS > inputs.json",
        &[],
        &["out"],
    );
    job.inputs.insert("samples".into(), Input::List(vec![c, a, b]));
    job.inputs
        .insert("lab".into(), Input::Labelled([("s2".into(), b), ("s1".into(), a)].into()));
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let out = built(&o).0["out"];
    assert_eq!(read_out(&e, &out, "list"), "c\na\nb\n", "list order is kept");
    assert_eq!(read_out(&e, &out, "lab"), "a\nb\n", "labelled inputs in label order");
    assert_eq!(read_out(&e, &out, "labels"), "s1 s2\n");
    let rel = |id: Id| format!("../../{}", id.digest.sharded_path());
    let expect = format!(
        "{{\"lab\":{{\"s1\":\"{}\",\"s2\":\"{}\"}},\"samples\":[\"{}\",\"{}\",\"{}\"]}}",
        rel(a), rel(b), rel(c), rel(a), rel(b)
    );
    assert_eq!(read_out(&e, &out, "inputs.json"), expect);
    // The copied inputs.json contains the input paths, so all three are references.
    let mut want = vec![a, b, c];
    want.sort();
    let mut got = e.store.refs(&out).unwrap();
    got.sort();
    assert_eq!(got, want);
}

#[test]
fn xin_root_for_scripts_that_cd() {
    if !scoped("xin_root_for_scripts_that_cd") {
        return;
    }
    let e = env();
    let a = run_build(&e.store, &e.sup, &sh(&e, "printf '1\\n2\\n' > lines", &[], &["out"]), &Hints::default()).unwrap();
    let data = built(&a).0["out"];
    let job = sh(
        &e,
        "out=$PWD; cd /tmp; wc -l < $XIN_ROOT/${in_data#../../}/lines > $out/count",
        &[("data", data)],
        &["out"],
    );
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    assert_eq!(read_out(&e, &built(&o).0["out"], "count").trim(), "2");
}

#[test]
fn enter_failed_attempt_and_gc() {
    if !scoped("enter_failed_attempt_and_gc") {
        return;
    }
    let e = env();
    let a = run_build(&e.store, &e.sup, &sh(&e, "echo input > x", &[], &["out"]), &Hints::default()).unwrap();
    let data = built(&a).0["out"];
    let job = sh(&e, "cat $in_data/x > partial; exit 1", &[("data", data)], &["out"]);
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let failed = o.failed.clone().unwrap();

    // Same sandbox again: inputs at the same relative paths, outputs writable from the
    // kept failure, the job's command in /etc/xin/rerun.
    let cmd = "cat partial > seen; cat $in_data/x >> seen; echo fixed > fixed; grep -q 'exit 1' /etc/xin/rerun && echo rerun-ok >> seen";
    let st = enter_failed(&e.store, &e.sup, &failed, Some(vec!["/bin/sh".into(), "-ec".into(), cmd.into()])).unwrap();
    assert!(st.success());
    let dir = e.store.root().join(&failed).join("out");
    assert_eq!(fs::read_to_string(dir.join("seen")).unwrap(), "input\ninput\nrerun-ok\n");
    assert_eq!(fs::read_to_string(dir.join("fixed")).unwrap(), "fixed\n");

    // gc failed: keep the newest N per IH.
    run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    assert_eq!(e.store.list_failed().unwrap().len(), 2);
    assert_eq!(e.store.gc_failed(1).unwrap(), 1);
    assert_eq!(e.store.list_failed().unwrap().len(), 1);
    assert_eq!(e.store.gc_failed(0).unwrap(), 1);
    assert!(e.store.list_failed().unwrap().is_empty());
}

#[test]
fn inputs_from_another_store_via_glue() {
    if !scoped("inputs_from_another_store_via_glue") {
        return;
    }
    let e = env();
    // An object that only exists in a second ("shared") store.
    let shared = Store::init(&e._tmp.path().join("shared"), InitOptions::default()).unwrap();
    let st = shared.stage().unwrap();
    fs::create_dir(st.payload()).unwrap();
    fs::write(st.payload().join("genome.fa"), ">chr1\nACGT\n").unwrap();
    let genome = shared.commit(&st, &Default::default()).unwrap().oh;
    drop(st);
    assert!(!e.store.available(&genome));
    e.store.add_glue(&genome, &shared).unwrap();
    assert!(e.store.available(&genome) && !e.store.has_object(&genome));

    let job = sh(&e, "cat $in_genome/genome.fa > copy; ln -s $in_genome/genome.fa link", &[("genome", genome)], &["out"]);
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let out = built(&o).0["out"];
    assert_eq!(read_out(&e, &out, "copy"), ">chr1\nACGT\n");
    // The relative reference resolves through the stub outside the sandbox too.
    assert_eq!(read_out(&e, &out, "link"), ">chr1\nACGT\n");
    assert_eq!(e.store.refs(&out).unwrap(), vec![genome]);
}

#[test]
fn memory_limit_kills_with_oom() {
    if !scoped("memory_limit_kills_with_oom") {
        return;
    }
    let e = env();
    let hints = Hints {
        limits: Limits {
            memory_bytes: Some(64 << 20),
            ..Limits::default()
        },
        ..Hints::default()
    };
    let o = run_build(&e.store, &e.sup, &sh(&e, "dd if=/dev/zero of=/dev/null bs=256M count=1", &[], &["out"]), &hints)
        .unwrap();
    assert_eq!(o.status, Status::Failed(Failure::OutOfMemory));
    assert!(o.usage.memory_peak_bytes <= 64 << 20);

    // The same job within its limit succeeds, and the peak is measured.
    let o = run_build(&e.store, &e.sup, &sh(&e, "dd if=/dev/zero of=/dev/null bs=32M count=1", &[], &["out"]), &hints)
        .unwrap();
    built(&o);
    assert!(o.usage.memory_peak_bytes >= 32 << 20, "peak {}", o.usage.memory_peak_bytes);
}

#[test]
fn cores_limit() {
    if !scoped("cores_limit") {
        return;
    }
    let e = env();
    let hints = Hints {
        limits: Limits {
            cpus: vec![0, 1],
            ..Limits::default()
        },
        ..Hints::default()
    };
    let o = run_build(&e.store, &e.sup, &sh(&e, "nproc > n; echo $OMP_NUM_THREADS > omp", &[], &["out"]), &hints).unwrap();
    let out = built(&o).0["out"];
    assert_eq!(read_out(&e, &out, "n"), "2\n");
    assert_eq!(read_out(&e, &out, "omp"), "2\n");
    eprintln!("cores method: {:?}", e.sup.cores_method());
}

#[test]
fn walltime_kills_the_whole_tree() {
    if !scoped("walltime_kills_the_whole_tree") {
        return;
    }
    let e = env();
    let hints = Hints {
        walltime: Some(Duration::from_millis(500)),
        ..Hints::default()
    };
    let o = run_build(&e.store, &e.sup, &sh(&e, "sleep 100 & sleep 100", &[], &["out"]), &hints).unwrap();
    assert_eq!(o.status, Status::Failed(Failure::Timeout));
    assert!(o.wall < Duration::from_secs(5));
}

#[test]
fn background_processes_do_not_survive() {
    if !scoped("background_processes_do_not_survive") {
        return;
    }
    let e = env();
    // The main process exits while a daemon keeps writing; sealing must still see a
    // quiet tree, and the output must not change after commit.
    let o = run_build(
        &e.store,
        &e.sup,
        &sh(&e, "(sleep 0.3; echo late > late) & echo done > done", &[], &["out"]),
        &Hints::default(),
    )
    .unwrap();
    let out = built(&o).0["out"];
    std::thread::sleep(Duration::from_millis(600));
    assert!(!e.store.object_path(&out).join("late").exists());
    assert_eq!(xin_store::hash_path(&e.store.object_path(&out)).unwrap().oh(), out);
}
