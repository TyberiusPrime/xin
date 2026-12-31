//! End-to-end builds in the real sandbox.
//!
//! Requirements: bubblewrap, a systemd user session with cgroup delegation, and
//! `XIN_BOOTSTRAP` pointing at a static busybox (the dev shell sets it). Each test
//! re-executes itself inside `systemd-run --user --scope -p Delegate=yes`.
//! Set `XIN_SKIP_SANDBOX_TESTS=1` where none of this exists (e.g. the Nix build sandbox).

use fs_err as fs;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use xin_sandbox::*;
use xin_store::{ClaimOutcome, ImportMode, InitOptions, LockFile, Log, NixPath, Oh, Store, Value};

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
        .args([
            name,
            "--exact",
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("XIN_IN_SCOPE", "1")
        .status()
        .expect("systemd-run");
    assert!(st.success(), "{name} failed inside its scope");
    false
}

const APPLETS: &[&str] = &[
    "sh", "echo", "cat", "wc", "id", "nproc", "pwd", "ls", "ln", "head", "dd", "sleep", "od",
    "touch", "chmod", "mkdir", "date", "printf", "tr", "tail", "cut", "grep", "wget",
];

struct Env {
    _tmp: tempfile::TempDir,
    store: Store,
    sup: Supervisor,
    base: Oh,
}

fn env() -> Env {
    let busybox = PathBuf::from(
        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP (static busybox) must be set"),
    );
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

/// A script's argv as the graph makes it, with arguments (D-134).
fn with_args(script: &str, args: impl IntoIterator<Item = Vec<u8>>) -> Vec<Vec<u8>> {
    exec::SCRIPT_PREFIX
        .iter()
        .map(|p| p.to_vec())
        .chain([
            script.as_bytes().to_vec(),
            exec::SCRIPT_FILE.as_bytes().to_vec(),
        ])
        .chain(args)
        .collect()
}

fn sh(e: &Env, script: &str, inputs: &[(&str, Oh)], outputs: &[&str]) -> BuildJob {
    BuildJob {
        base: e.base.into(),
        argv: vec![
            b"/bin/sh".to_vec(),
            b"-ec".to_vec(),
            script.as_bytes().to_vec(),
        ],
        env: BTreeMap::new(),
        inputs: inputs
            .iter()
            .map(|(n, id)| (n.to_string(), Input::one(*id)))
            .collect(),
        path: vec![],
        outputs: outputs.iter().map(|s| s.to_string()).collect(),
        salt: String::new(),
        list_env: true,
        kind: xin_sandbox::JobKind::Build,
        secrets: Default::default(),
        cpu: None,
    }
}

fn built(o: &Outcome) -> (&BTreeMap<String, Oh>, &ClaimOutcome) {
    match &o.status {
        Status::Built { outputs, claim } => (outputs, claim),
        Status::Failed(f) => panic!("build failed: {f:?} (record {})", o.record),
    }
}

fn read_out(e: &Env, oh: &Oh, file: &str) -> String {
    fs::read_to_string(e.store.object_path(oh).join(file)).unwrap()
}

fn log(e: &Env, id: &Log) -> String {
    e.store.read_log(id).unwrap()
}

#[test]
fn hello_and_rebuild_is_same() {
    if !scoped("hello_and_rebuild_is_same") {
        return;
    }
    let e = env();
    let job = sh(
        &e,
        "echo hello > greeting; echo to-stderr >&2",
        &[],
        &["out"],
    );
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let (outs, claim) = built(&o);
    assert_eq!(claim, &ClaimOutcome::New);
    assert_eq!(read_out(&e, &outs["out"], "greeting"), "hello\n");
    assert_eq!(log(&e, &o.stderr), "to-stderr\n");
    assert_eq!(e.store.lookup(&o.ih).unwrap().unwrap().outputs, *outs);
    // The execution record is canonical and names the outputs.
    let rec = fs::read(e.store.root().join(&o.record)).unwrap();
    let Value::Object(m) = Value::decode_lenient(&rec).unwrap() else {
        panic!()
    };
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
    assert_eq!(
        read_out(&e, &out, "netdevs"),
        "lo\n",
        "no network but loopback (D-29)"
    );
    assert_eq!(
        read_out(&e, &out, "base_year"),
        "1980\n",
        "inputs carry normalized mtimes"
    );
}

#[test]
fn inputs_are_relative_readonly_and_referenced() {
    if !scoped("inputs_are_relative_readonly_and_referenced") {
        return;
    }
    let e = env();
    let a = run_build(
        &e.store,
        &e.sup,
        &sh(&e, "printf 'a\\nb\\nc\\n' > lines", &[], &["out"]),
        &Hints::default(),
    )
    .unwrap();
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
    assert_eq!(
        read_out(&e, &out, "where"),
        format!("../../{}\n", data.digest.sharded_path())
    );
    assert_eq!(read_out(&e, &out, "ro"), "readonly\n");
    // The relative symlink works outside the sandbox too (same store).
    assert_eq!(
        fs::read_to_string(e.store.object_path(&out).join("link")).unwrap(),
        "a\nb\nc\n"
    );
    assert_eq!(
        e.store.refs(&out).unwrap(),
        vec![data],
        "reference recorded (runtime closure)"
    );
}

#[test]
fn multiple_outputs() {
    if !scoped("multiple_outputs") {
        return;
    }
    let e = env();
    let job = sh(
        &e,
        "echo table > t.tsv; echo plot > $out_plots/p.svg",
        &[],
        &["out", "plots"],
    );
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
    let o = run_build(
        &e.store,
        &e.sup,
        &sh(&e, "echo fine > ok; pwd > where", &[], &["out"]),
        &Hints::default(),
    )
    .unwrap();
    match &o.status {
        Status::Failed(Failure::Commit(msg)) => {
            assert!(msg.contains("absolute path captured"), "{msg}")
        }
        other => panic!("{other:?}"),
    }
    assert!(
        e.store.lookup(&o.ih).unwrap().is_none(),
        "no realisation for a failed build"
    );
    // The capture is reported with location and context ...
    assert_eq!(o.captures_total, 1);
    let c = &o.captures[0];
    assert_eq!(
        (c.path.to_str().unwrap(), c.offset, c.pattern.as_str()),
        ("where", 0, "sandbox root")
    );
    assert!(
        c.excerpt.starts_with("/xin-") && c.excerpt.ends_with("/o/_out/out\n"),
        "{}",
        c.excerpt
    );
    let rec = Value::decode_lenient(&fs::read(e.store.root().join(&o.record)).unwrap()).unwrap();
    let Value::Object(rec) = rec else { panic!() };
    let Some(Value::Array(caps)) = rec.get("captures") else {
        panic!("{rec:?}")
    };
    assert!(
        matches!(&caps[0], Value::Object(c) if c.contains_key("excerpt")),
        "{caps:?}"
    );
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
    let o = run_build(
        &e.store,
        &e.sup,
        &sh(&e, "echo oops >&2; exit 3", &[], &["out"]),
        &Hints::default(),
    )
    .unwrap();
    assert_eq!(o.status, Status::Failed(Failure::Exit(3)));
    assert_eq!(log(&e, &o.stderr), "oops\n");
    assert!(
        o.failed.is_some(),
        "failed outputs are kept for every failure"
    );
}

#[test]
fn list_and_labelled_inputs() {
    if !scoped("list_and_labelled_inputs") {
        return;
    }
    let e = env();
    let mk = |content: &str| {
        let o = run_build(
            &e.store,
            &e.sup,
            &sh(&e, &format!("echo {content} > x"), &[], &["out"]),
            &Hints::default(),
        )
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
    job.inputs.insert("samples".into(), Input::list([c, a, b]));
    job.inputs.insert(
        "lab".into(),
        Input::labelled([("s2".into(), b), ("s1".into(), a)]),
    );
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let out = built(&o).0["out"];
    assert_eq!(
        read_out(&e, &out, "list"),
        "c\na\nb\n",
        "list order is kept"
    );
    assert_eq!(
        read_out(&e, &out, "lab"),
        "a\nb\n",
        "labelled inputs in label order"
    );
    assert_eq!(read_out(&e, &out, "labels"), "s1 s2\n");
    let rel = |id: Oh| {
        format!(
            "{{\"kind\":\"xin\",\"path\":\"../../{}\"}}",
            id.digest.sharded_path()
        )
    };
    let expect = format!(
        "{{\"lab\":{{\"s1\":{},\"s2\":{}}},\"samples\":[{},{},{}]}}",
        rel(a),
        rel(b),
        rel(c),
        rel(a),
        rel(b)
    );
    assert_eq!(json(&read_out(&e, &out, "inputs.json")), json(&expect));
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
    let a = run_build(
        &e.store,
        &e.sup,
        &sh(&e, "printf '1\\n2\\n' > lines", &[], &["out"]),
        &Hints::default(),
    )
    .unwrap();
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

/// A built job's sandbox again, with copies of its outputs that can be changed: the result
/// stays as it is.
#[test]
fn enter_built_with_copies() {
    if !scoped("enter_built_with_copies") {
        return;
    }
    let e = env();
    let script = "mkdir -p d; echo made > d/f; ln -s d/f link; echo two > $out_two/t";
    let job = sh(&e, script, &[], &["out", "two"]);
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let outputs = built(&o).0.clone();
    // What is in this process's directory for temporary files.
    let tmp = || -> std::collections::BTreeSet<PathBuf> {
        let ls = |d: PathBuf| fs::read_dir(d).unwrap().map(|e| e.unwrap().path());
        ls(e.store.root().join("tmp")).flat_map(ls).collect()
    };
    let before = tmp();
    let enter = |outputs: &BTreeMap<String, Oh>, script: &str| {
        let argv = ["/bin/sh", "-ec", script].map(Into::into).to_vec();
        enter_built(&e.store, &e.sup, &o.ih, outputs, Some(argv)).unwrap()
    };
    let st = enter(
        &outputs,
        r#"
        [ "$(cat link)" = made ]; [ -L link ]
        [ "$(cat $out_two/t)" = two ]; grep -q 'echo made' /etc/xin/rerun
        echo more >> d/f; [ "$(wc -l < d/f)" = 2 ]
        echo new > new; echo new > d/new"#,
    );
    assert!(st.success(), "{st}");
    let out = e.store.object_path(&outputs["out"]);
    assert_eq!(read_out(&e, &outputs["out"], "d/f"), "made\n");
    assert!(!out.join("new").exists() && !out.join("d/new").exists());
    // The command's own exit status; an output that isn't there is an empty directory.
    let only_two = [("two".to_owned(), outputs["two"])].into();
    let st = enter(
        &only_two,
        r#"[ -z "$(ls -A .)" ]; [ -f $out_two/t ]; exit 7"#,
    );
    assert_eq!(st.code(), Some(7));
    // Nothing is left behind.
    assert_eq!(tmp(), before);
}

/// D-197: an impure job sees what it declares of the host, and nothing else; the run's record has
/// what that came to, and its sandbox can be entered again with it.
#[test]
fn impure_jobs_get_what_they_declare() {
    if !scoped("impure_jobs_get_what_they_declare") {
        return;
    }
    let e = env();
    // SAFETY: the scoped test runs alone in its process.
    unsafe { std::env::set_var("XIN_TEST_GPU", "gpu 1") };
    unsafe { std::env::set_var("TEST_GPU", "gpu 1") };
    let open = |info: &str| Holes {
        host_paths: ["/dev/kms?", "/etc/os-release", "/sys/kernel"]
            .map(String::from)
            .into(),
        host_env: ["TEST_GPU", "TEST_NOT_SET"].map(String::from).into(),
        network: true,
        info: Some(info.to_owned()),
    };
    let look = r#"[ -c /dev/kmsg ]; [ -s /etc/os-release ]; [ -d /sys/kernel ]; [ "$TEST_GPU" = "gpu 1" ]
        [ -z "${TEST_NOT_SET+x}${XIN_TEST_GPU+x}" ]; grep -q nobody /etc/passwd"#;
    let mut job = sh(
        &e,
        &format!("{look}; echo no > /etc/os-release && exit 9; echo ran > f; ls > g; ls /tmp >> g"),
        &[],
        &["out"],
    );
    job.kind = JobKind::Impure;
    let hints = |info: &str| Hints {
        holes: Some(open(info).open().unwrap().into()),
        ..Default::default()
    };
    // `info` leaves nothing behind.
    let o = run_build(
        &e.store,
        &e.sup,
        &job,
        &hints("cat /etc/os-release > left; echo left > /tmp/left; echo version 5"),
    )
    .unwrap();
    let outputs = built(&o).0.clone();
    assert_eq!(read_out(&e, &outputs["out"], "g"), "f\ng\n");
    assert_eq!(o.ih, JobKind::Impure.ih(&outputs["out"]));
    let info = Info {
        status: "ok".into(),
        output: "version 5\n".into(),
    };
    assert_eq!(o.info, Some(info));
    let records = e.store.exec_records(&o.ih).unwrap();
    let text = String::from_utf8(records[0].1.pretty()).unwrap();
    for want in ["/dev/kms?", "\"/dev/kmsg\"", "gpu 1", "version 5"] {
        assert!(text.contains(want), "{want}: {text}");
    }
    let argv = ["/bin/sh", "-ec", look].map(Into::into).to_vec();
    let st = enter_built(&e.store, &e.sup, &o.ih, &outputs, Some(argv)).unwrap();
    assert!(st.success(), "{st}");

    // Failing, it doesn't fail the job.
    let o = run_build(&e.store, &e.sup, &job, &hints("echo no driver; exit 3")).unwrap();
    built(&o);
    let info = o.info.unwrap();
    assert_eq!(
        (info.status.as_str(), info.output.as_str()),
        ("exit code 3", "no driver\n")
    );

    // Without them there is nothing.
    let none = "[ ! -e /dev/kmsg ]; [ ! -e /etc/os-release ]; [ ! -e /sys ]; [ -z \"$TEST_GPU\" ]";
    let mut job = sh(&e, none, &[], &["out"]);
    job.kind = JobKind::Impure;
    let hints = Hints {
        holes: Some(Holes::default().open().unwrap().into()),
        ..Default::default()
    };
    built(&run_build(&e.store, &e.sup, &job, &hints).unwrap());
}

#[test]
fn enter_failed_attempt_and_gc() {
    if !scoped("enter_failed_attempt_and_gc") {
        return;
    }
    let e = env();
    let a = run_build(
        &e.store,
        &e.sup,
        &sh(&e, "echo input > x", &[], &["out"]),
        &Hints::default(),
    )
    .unwrap();
    let data = built(&a).0["out"];
    let job = sh(
        &e,
        "cat $in_data/x > partial; echo to-stderr >&2; exit 1",
        &[("data", data)],
        &["out"],
    );
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let failed = o.failed.clone().unwrap();
    // Its logs next to its outputs (D-79).
    assert_eq!(log(&e, &o.stderr), "to-stderr\n");
    assert_eq!(log(&e, &o.stdout), "");

    // Same sandbox again: inputs at the same relative paths, outputs writable from the
    // kept failure, the job's command in /etc/xin/rerun.
    let cmd = "cat partial > seen; cat $in_data/x >> seen; echo fixed > fixed; grep -q 'exit 1' /etc/xin/rerun && echo rerun-ok >> seen";
    let st = enter_failed(
        &e.store,
        &e.sup,
        &failed,
        Some(vec!["/bin/sh".into(), "-ec".into(), cmd.into()]),
    )
    .unwrap();
    assert!(st.success());
    let dir = e.store.root().join(&failed).join("out");
    assert_eq!(
        fs::read_to_string(dir.join("seen")).unwrap(),
        "input\ninput\nrerun-ok\n"
    );
    assert_eq!(fs::read_to_string(dir.join("fixed")).unwrap(), "fixed\n");

    // gc failed: every attempt goes.
    run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    assert_eq!(e.store.list_failed().unwrap().len(), 2);
    assert_eq!(e.store.gc_failed(true).unwrap(), 2);
    assert_eq!(e.store.list_failed().unwrap().len(), 2);
    assert_eq!(e.store.gc_failed(false).unwrap(), 2);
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

    let job = sh(
        &e,
        "cat $in_genome/genome.fa > copy; ln -s $in_genome/genome.fa link",
        &[("genome", genome)],
        &["out"],
    );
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
    let o = run_build(
        &e.store,
        &e.sup,
        &sh(
            &e,
            "dd if=/dev/zero of=/dev/null bs=256M count=1",
            &[],
            &["out"],
        ),
        &hints,
    )
    .unwrap();
    assert_eq!(o.status, Status::Failed(Failure::OutOfMemory));
    assert!(o.usage.memory_peak_bytes <= 64 << 20);

    // The same job within its limit succeeds, and the peak is measured.
    let o = run_build(
        &e.store,
        &e.sup,
        &sh(
            &e,
            "dd if=/dev/zero of=/dev/null bs=32M count=1",
            &[],
            &["out"],
        ),
        &hints,
    )
    .unwrap();
    built(&o);
    assert!(
        o.usage.memory_peak_bytes >= 32 << 20,
        "peak {}",
        o.usage.memory_peak_bytes
    );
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
    let o = run_build(
        &e.store,
        &e.sup,
        &sh(&e, "nproc > n; echo $OMP_NUM_THREADS > omp", &[], &["out"]),
        &hints,
    )
    .unwrap();
    let out = built(&o).0["out"];
    assert_eq!(read_out(&e, &out, "n"), "2\n");
    assert_eq!(read_out(&e, &out, "omp"), "2\n");
    eprintln!("cores method: {:?}", e.sup.cores_method());
}

#[test]
fn timeout_kills_the_whole_tree() {
    if !scoped("timeout_kills_the_whole_tree") {
        return;
    }
    let e = env();
    let hints = Hints {
        timeout: Some(Duration::from_millis(500)),
        ..Hints::default()
    };
    let o = run_build(
        &e.store,
        &e.sup,
        &sh(&e, "sleep 100 & sleep 100", &[], &["out"]),
        &hints,
    )
    .unwrap();
    assert_eq!(
        o.status,
        Status::Failed(Failure::Timeout(Duration::from_millis(500)))
    );
    assert!(o.wall < Duration::from_secs(5));
}

/// Run by `deadlock_is_killed` inside the sandbox, a no-op otherwise: a thread holds a lock
/// when the process forks, and the child takes it (D-82).
#[test]
fn deadlock_helper() {
    use std::sync::{Arc, Barrier, Mutex};
    if std::env::var_os("XIN_DEADLOCK_HELPER").is_none() {
        return;
    }
    let lock = Arc::new(Mutex::new(()));
    let held = Arc::new(Barrier::new(2));
    let (l, h) = (lock.clone(), held.clone());
    std::thread::spawn(move || {
        let _g = l.lock().unwrap();
        h.wait();
        std::thread::park();
    });
    held.wait();
    // SAFETY: the child only takes the lock (and never gets it).
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        drop(lock.lock());
        unsafe { libc::_exit(0) };
    }
    unsafe { libc::waitpid(pid, std::ptr::null_mut(), 0) };
}

#[test]
fn deadlock_is_killed() {
    if !scoped("deadlock_is_killed") {
        return;
    }
    let e = env();
    // This test binary and the shared libraries it has loaded, as an input.
    let dir = e._tmp.path().join("helper");
    fs::create_dir(&dir).unwrap();
    fs::copy(std::env::current_exe().unwrap(), dir.join("exe")).unwrap();
    let mut ld = None;
    for line in fs::read_to_string("/proc/self/maps").unwrap().lines() {
        let Some(path) = line
            .split_whitespace()
            .nth(5)
            .filter(|p| p.starts_with('/') && p.contains(".so"))
        else {
            continue;
        };
        let name = Path::new(path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        if name.starts_with("ld-linux") {
            ld = Some(name.clone());
        }
        if !dir.join(&name).exists() {
            fs::copy(path, dir.join(&name)).unwrap();
        }
    }
    let ld = ld.expect("the dynamic loader is mapped");
    let (helper, _) = e.store.ingest(&dir).unwrap();
    let script =
        format!("$in_h/{ld} --library-path $in_h $in_h/exe deadlock_helper --exact --nocapture");
    let mut job = sh(&e, &script, &[("h", helper)], &["out"]);
    job.env.insert("XIN_DEADLOCK_HELPER".into(), b"1".to_vec());
    let hints = Hints {
        timeout: Some(Duration::from_secs(60)),
        // Scanned every 100 ms (a quarter of it).
        deadlock_after: Some(Duration::from_millis(400)),
        ..Hints::default()
    };
    let o = run_build(&e.store, &e.sup, &job, &hints).unwrap();
    match &o.status {
        Status::Failed(Failure::Deadlock(d)) => {
            assert!(
                d.starts_with("deadlock_helper (pid ")
                    && d.ends_with("): its thread waits on a lock nothing can release"),
                "{d}"
            );
        }
        s => panic!("expected a deadlock, got {s:?}\n{}", log(&e, &o.stderr)),
    }
    assert!(
        o.wall < Duration::from_secs(20),
        "killed long before its timeout: {:?}",
        o.wall
    );
    let rec = fs::read_to_string(e.store.root().join(&o.record)).unwrap();
    assert!(rec.contains("\"deadlock\""), "{rec}");

    // A job that only sleeps, for more than twice the watchdog's duration, is left alone.
    let o = run_build(&e.store, &e.sup, &sh(&e, "sleep 1", &[], &["out"]), &hints).unwrap();
    built(&o);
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
        &sh(
            &e,
            "(sleep 0.3; echo late > late) & echo done > done",
            &[],
            &["out"],
        ),
        &Hints::default(),
    )
    .unwrap();
    let out = built(&o).0["out"];
    std::thread::sleep(Duration::from_millis(600));
    assert!(!e.store.object_path(&out).join("late").exists());
    assert_eq!(
        xin_store::hash_path(&e.store.object_path(&out))
            .unwrap()
            .oh(),
        out
    );
}

// ---- nix nodes (D-35) ----

/// Nix tests need a Nix daemon and `XIN_BOOTSTRAP` inside `/nix/store` (the test flake
/// takes busybox from there, so it needs neither nixpkgs nor network).
fn nix_ok(name: &str) -> bool {
    let bb = std::env::var("XIN_BOOTSTRAP").unwrap_or_default();
    if std::env::var_os("XIN_SKIP_NIX_TESTS").is_some()
        || !bb.starts_with("/nix/store/")
        || !nix::available()
    {
        eprintln!(
            "{name}: skipped (needs Nix and XIN_BOOTSTRAP in /nix/store; or XIN_SKIP_NIX_TESTS)"
        );
        return false;
    }
    true
}

const TEST_FLAKE: &str = r#"{
  inputs.bb = { url = "path:@BB@"; flake = false; };
  outputs = { self, bb }: let
    system = "x86_64-linux";
    sh = name: cmd: derivation { inherit name system; builder = "${bb}/bin/busybox"; args = [ "sh" "-c" cmd ]; PATH = "${bb}/bin"; };
    msg = sh "msg" "echo @MESSAGE@ > $out";
  in {
    packages.${system} = {
      inherit msg;
      default = sh "greet" ''
        busybox mkdir -p $out/bin
        printf '#!/bin/sh\nread x < ${msg}; echo "$x"\n' > $out/bin/greet
        busybox chmod +x $out/bin/greet
      '';
      base = sh "base" ''
        busybox mkdir -p $out/bin
        for a in sh echo cat ls; do busybox ln -s ${bb}/bin/busybox $out/bin/$a; done
      '';
    };
  };
}
"#;

/// Write the test flake into `dir` and lock it. Packages: `default` (bin/greet, which
/// reads `msg`, so its closure is {greet, msg}), `msg`, and `base` (a tiny base env).
fn test_flake(dir: &Path, message: &str) -> String {
    let bb = PathBuf::from(std::env::var("XIN_BOOTSTRAP").unwrap());
    let bb = bb.parent().unwrap().parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("flake.nix"),
        TEST_FLAKE
            .replace("@BB@", bb.to_str().unwrap())
            .replace("@MESSAGE@", message),
    )
    .unwrap();
    let flake = format!("path:{}", dir.display());
    let st = Command::new("nix")
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "flake",
            "lock",
            &flake,
        ])
        .status()
        .unwrap();
    assert!(st.success());
    flake
}

fn nix_job(e: &Env, script: &str, tools: &[(&str, &NixPath)]) -> BuildJob {
    let mut job = sh(e, script, &[], &["out"]);
    for (name, p) in tools {
        job.inputs
            .insert(name.to_string(), Input::one((*p).clone()));
        job.path.push(name.to_string());
    }
    job
}

/// A flake with one input, `dep` (a flake giving `msg`), and a package `default` whose
/// output is `dep`'s message; locked against `dep_url`.
fn flake_with_dep(dir: &Path, dep_url: &str) -> String {
    let bb = PathBuf::from(std::env::var("XIN_BOOTSTRAP").unwrap());
    let bb = bb.parent().unwrap().parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("flake.nix"),
        format!(
            r#"{{
  inputs.bb = {{ url = "path:{bb}"; flake = false; }};
  inputs.dep.url = "{dep_url}";
  outputs = {{ self, bb, dep }}: {{
    packages.x86_64-linux.default = derivation {{
      name = "said"; system = "x86_64-linux"; builder = "${{bb}}/bin/busybox";
      args = [ "sh" "-c" "echo ${{dep.msg}} > $out" ];
    }};
  }};
}}
"#,
            bb = bb.display()
        ),
    )
    .unwrap();
    let flake = format!("path:{}", dir.display());
    let st = Command::new("nix")
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "flake",
            "lock",
            &flake,
        ])
        .status()
        .unwrap();
    assert!(st.success());
    flake
}

/// A flake giving only `msg`.
fn msg_flake(dir: &Path, msg: &str) -> String {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("flake.nix"),
        format!("{{ outputs = _: {{ msg = \"{msg}\"; }}; }}\n"),
    )
    .unwrap();
    format!("path:{}", dir.display())
}

/// D-141: a flake's own input replaced, as `--override-input` does: for an attribute, and for
/// an expression (read through a wrapper flake, since `builtins.getFlake` takes no overrides).
/// The override is locked and pinned; another override is another pin.
#[test]
fn nix_flake_input_overrides() {
    if !nix_ok("nix_flake_input_overrides") || !scoped("nix_flake_input_overrides") {
        return;
    }
    let e = env();
    let tmp = e._tmp.path();
    let b1 = msg_flake(&tmp.join("b1"), "from-b1");
    let b2 = msg_flake(&tmp.join("b2"), "from-b2");
    let flake = flake_with_dep(&tmp.join("a"), &b1);
    let mut lock = LockFile::load(&tmp.join("xin.lock")).unwrap();
    let said = |r: &Resolved| fs::read_to_string(r.paths[0].as_path()).unwrap();

    let plain = resolve(&e.store, &mut lock, &NixSpec::attr(&flake, None), None).unwrap();
    assert_eq!(said(&plain), "from-b1\n");
    assert!(plain.overrides.is_empty());

    let overridden = BTreeMap::from([("dep".to_owned(), b2.clone())]);
    let attr = NixSpec {
        overrides: overridden.clone(),
        ..NixSpec::attr(&flake, None)
    };
    let r = resolve(&e.store, &mut lock, &attr, None).unwrap();
    assert_eq!(said(&r), "from-b2\n");
    assert_eq!(r.how, How::Resolved);
    let locked = &r.overrides["dep"];
    assert!(
        locked.starts_with(&b2) && locked.contains("narHash="),
        "{locked}"
    );
    assert_ne!(attr.value(), NixSpec::attr(&flake, None).value());

    let expr = NixSpec {
        overrides: overridden.clone(),
        ..NixSpec::expr(&flake, "pkgs: pkgs.default")
    };
    let r = resolve(&e.store, &mut lock, &expr, None).unwrap();
    assert_eq!(said(&r), "from-b2\n");
    let fi = NixSpec {
        overrides: overridden,
        ..NixSpec::expr(&flake, "_: builtins.toFile \"m\" f.inputs.dep.msg")
    };
    let r = resolve(&e.store, &mut lock, &fi, None).unwrap();
    assert_eq!(fs::read_to_string(r.paths[0].as_path()).unwrap(), "from-b2");

    // Local, so read again: the same override is unchanged; an edit of it is seen.
    assert_eq!(
        resolve(&e.store, &mut lock, &attr, None).unwrap().how,
        How::Unchanged
    );
    msg_flake(&tmp.join("b2"), "from-b2-edited");
    let r = resolve(&e.store, &mut lock, &attr, None).unwrap();
    assert_eq!(
        (said(&r).as_str(), r.how),
        ("from-b2-edited\n", How::Resolved)
    );
}

/// Only what is local is read again: a remote override of a local flake stays as pinned, however
/// much upstream moves, and so does a remote flake with a local override.
#[test]
fn nix_remote_parts_of_a_local_flake_stay_pinned() {
    if !nix_ok("nix_remote_parts_of_a_local_flake_stay_pinned")
        || !scoped("nix_remote_parts_of_a_local_flake_stay_pinned")
    {
        return;
    }
    let e = env();
    let tmp = e._tmp.path();
    let mut lock = LockFile::load(&tmp.join("xin.lock")).unwrap();
    let said = |r: &Resolved| fs::read_to_string(r.paths[0].as_path()).unwrap();
    // "Remote": a tarball's url, whose content can change as a branch does.
    let tarball = |name: &str| {
        let f = tmp.join(format!("{name}.tar"));
        let st = Command::new("tar")
            .arg("-C")
            .arg(tmp)
            .arg("-cf")
            .arg(&f)
            .arg(name)
            .status()
            .unwrap();
        assert!(st.success());
        format!("tarball+file://{}", f.display())
    };
    let b1 = msg_flake(&tmp.join("b1"), "from-b1");
    let local = flake_with_dep(&tmp.join("a"), &b1);

    // A local flake, a remote override.
    msg_flake(&tmp.join("up"), "upstream");
    let up = tarball("up");
    let spec = NixSpec {
        overrides: BTreeMap::from([("dep".to_owned(), up)]),
        ..NixSpec::attr(&local, None)
    };
    let first = resolve(&e.store, &mut lock, &spec, None).unwrap();
    assert_eq!(said(&first), "upstream\n");
    msg_flake(&tmp.join("up"), "upstream-moved");
    tarball("up");
    assert_eq!(
        nix::planned(&lock, &spec).unwrap(),
        Some(first.paths.clone())
    );
    let again = resolve(&e.store, &mut lock, &spec, None).unwrap();
    assert_eq!((again.how, said(&again)), (How::Unchanged, said(&first)));

    // A remote flake, a local override: an edit of the override is seen, upstream isn't.
    let far = tarball("a");
    let b2 = msg_flake(&tmp.join("b2"), "from-b2");
    let spec = NixSpec {
        overrides: BTreeMap::from([("dep".to_owned(), b2)]),
        ..NixSpec::attr(&far, None)
    };
    let first = resolve(&e.store, &mut lock, &spec, None).unwrap();
    assert_eq!(said(&first), "from-b2\n");
    fs::write(tmp.join("a/moved"), "").unwrap();
    tarball("a");
    let again = resolve(&e.store, &mut lock, &spec, None).unwrap();
    assert_eq!((again.how, &again.locked), (How::Unchanged, &first.locked));
    msg_flake(&tmp.join("b2"), "from-b2-edited");
    assert_eq!(nix::planned(&lock, &spec).unwrap(), None);
    let edited = resolve(&e.store, &mut lock, &spec, None).unwrap();
    assert_eq!(
        (edited.how, said(&edited).as_str(), &edited.locked),
        (How::Resolved, "from-b2-edited\n", &first.locked)
    );
}

#[test]
fn nix_tool_on_path_with_its_closure_only() {
    if !nix_ok("nix_tool_on_path_with_its_closure_only")
        || !scoped("nix_tool_on_path_with_its_closure_only")
    {
        return;
    }
    let e = env();
    let dir = e._tmp.path().join("flake");
    let flake = test_flake(&dir, "hello-from-nix");
    let mut lock = LockFile::load(&e._tmp.path().join("xin.lock")).unwrap();
    let spec = NixSpec::attr(&flake, None);
    let r = resolve(&e.store, &mut lock, &spec, Some("tools.greet")).unwrap();
    assert_eq!(r.how, How::Resolved);
    let [greet] = &r.paths[..] else {
        panic!("{:?}", r.paths)
    };
    assert!(greet.basename().ends_with("-greet"));

    // Imported and rooted: one record per closure path, one GC root for the top.
    let rec = e.store.nix_import(greet).unwrap().unwrap();
    let [msg] = &rec.refs[..] else {
        panic!("{:?}", rec.refs)
    };
    assert!(e.store.nix_import(msg).unwrap().is_some());
    let root = e.store.root().join("roots/nix").join(greet.basename());
    assert_eq!(fs::read_link(&root).unwrap(), greet.as_path());

    let job = nix_job(
        &e,
        "greet > said; echo $in_greet > where; ls /nix/store > visible; cat $XIN_INPUTS > inputs",
        &[("greet", greet)],
    );
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let out = built(&o).0["out"];
    assert_eq!(read_out(&e, &out, "said"), "hello-from-nix\n");
    assert_eq!(read_out(&e, &out, "where"), format!("{greet}\n"));
    let mut want = [greet.basename(), msg.basename()];
    want.sort();
    assert_eq!(
        read_out(&e, &out, "visible"),
        want.join("\n") + "\n",
        "only the closure is mounted"
    );
    assert_eq!(
        json(&read_out(&e, &out, "inputs")),
        json(&format!(
            "{{\"greet\":{{\"kind\":\"nix\",\"path\":\"{greet}\"}}}}"
        ))
    );
    // `where` names greet and `visible` both basenames: runtime Nix references.
    let mut refs = vec![greet.clone(), msg.clone()];
    refs.sort();
    assert_eq!(e.store.nix_refs(&out).unwrap(), refs);

    // A downstream job gets that runtime dependency mounted without declaring it.
    let down = sh(
        &e,
        "p=$(cat $in_up/where); $p/bin/greet > again",
        &[("up", out)],
        &["out"],
    );
    let o2 = run_build(&e.store, &e.sup, &down, &Hints::default()).unwrap();
    assert_eq!(
        read_out(&e, &built(&o2).0["out"], "again"),
        "hello-from-nix\n"
    );

    // Traced: which files of a Nix path it used, by path; the closure's others too.
    let traced = run_build(
        &e.store,
        &e.sup,
        &job,
        &Hints {
            trace: true,
            ..Hints::default()
        },
    )
    .unwrap();
    let rec = json(&fs::read_to_string(e.store.root().join(&traced.record)).unwrap());
    let Value::Object(rec) = rec else { panic!() };
    assert!(
        !rec.contains_key("kind"),
        "only netbuilds and hosts have one"
    );
    let Value::Object(acc) = &rec["accessed"] else {
        panic!("{:?}", rec["accessed"])
    };
    let Value::Object(objects) = &acc["objects"] else {
        panic!()
    };
    let paths = |p: &NixPath| match objects.get(p.as_str()) {
        Some(Value::Object(o)) => o["paths"].clone(),
        o => panic!("{p}: {o:?}"),
    };
    assert_eq!(paths(greet), Value::Array(vec![Value::str("bin/greet")]));
    assert_eq!(paths(msg), Value::Array(vec![Value::str("")]));

    // Copied to another store, the result brings what it needs of Nix, rooted there.
    let lab = Store::init(&e._tmp.path().join("lab"), InitOptions::default()).unwrap();
    let outputs = BTreeMap::from([("out".to_owned(), out)]);
    place::copy_result(&e.store, &lab, &o.ih, &outputs, None, None, Some("lab")).unwrap();
    for p in [greet, msg] {
        assert!(lab.has_nix_root(p) && lab.nix_import(p).unwrap().is_some());
    }

    // A path copied there stays so when what needs it is imported.
    let far = Store::init(&e._tmp.path().join("far"), InitOptions::default()).unwrap();
    nix::import_rooted(&far, std::slice::from_ref(msg)).unwrap();
    far.copy_nix_import(&far.nix_import(msg).unwrap().unwrap())
        .unwrap();
    nix::import_rooted(&far, std::slice::from_ref(greet)).unwrap();
    let rooted = |p| far.nix_import(p).unwrap().unwrap().mode == ImportMode::Rooted;
    assert_eq!((rooted(msg), rooted(greet)), (false, true));

    // The recipe records the store path, so IH follows the Nix path.
    let recipe = fs::read_to_string(
        e.store
            .root()
            .join("d")
            .join(format!("{}.json", o.ih.digest.sharded_path())),
    )
    .unwrap();
    assert!(
        recipe.contains(&format!("\"greet\":\"{greet}\"")),
        "{recipe}"
    );
}

#[test]
fn nix_lock_pins_and_local_flakes_are_rechecked() {
    if !nix_ok("nix_lock_pins_and_local_flakes_are_rechecked")
        || !scoped("nix_lock_pins_and_local_flakes_are_rechecked")
    {
        return;
    }
    let e = env();
    let dir = e._tmp.path().join("flake");
    let lock_path = e._tmp.path().join("xin.lock");
    let flake = test_flake(&dir, "first");
    let spec = NixSpec::attr(&flake, Some("msg"));

    let mut lock = LockFile::load(&lock_path).unwrap();
    let first = resolve(&e.store, &mut lock, &spec, Some("j")).unwrap();
    assert_eq!(first.how, How::Resolved);
    lock.save().unwrap();

    // Unchanged local flake: re-checked (source hash), not re-evaluated.
    let mut lock = LockFile::load(&lock_path).unwrap();
    let again = resolve(&e.store, &mut lock, &spec, Some("j")).unwrap();
    assert_eq!((again.how, &again.paths), (How::Unchanged, &first.paths));

    // Editing the flake changes its source hash: re-resolved and re-pinned.
    test_flake(&dir, "second");
    let changed = resolve(&e.store, &mut lock, &spec, Some("j")).unwrap();
    assert_eq!(changed.how, How::Resolved);
    assert_ne!(changed.paths, first.paths);
    assert_eq!(
        fs::read_to_string(changed.paths[0].as_path()).unwrap(),
        "second\n"
    );
    lock.save().unwrap();
    let text = fs::read_to_string(&lock_path).unwrap();
    assert!(
        text.contains(changed.paths[0].as_str()) && !text.contains(first.paths[0].as_str()),
        "{text}"
    );

    // A remote (non-local) ref is answered from its pin without asking Nix.
    let remote = NixSpec::attr("github:example/does-not-exist", Some("x"));
    lock.pin(
        &remote.value(),
        Value::object([
            ("locked", Value::str("github:example/does-not-exist/0000")),
            ("source_nar_hash", Value::str("sha256-x")),
            (
                "paths",
                Value::Array(vec![Value::str(changed.paths[0].as_str())]),
            ),
        ]),
        None,
    );
    assert_eq!(
        nix::planned(&lock, &remote).unwrap(),
        Some(changed.paths.clone())
    );
    let pinned = resolve(&e.store, &mut lock, &remote, None).unwrap();
    assert_eq!((pinned.how, &pinned.paths), (How::Pinned, &changed.paths));

    // A dry run asks a local flake for its source: the pin holds, or it would be resolved.
    assert_eq!(nix::planned(&lock, &spec).unwrap(), Some(changed.paths));
    let other = NixSpec::attr(&flake, Some("default"));
    assert_eq!(nix::planned(&lock, &other).unwrap(), None);
    test_flake(&dir, "third");
    assert_eq!(nix::planned(&lock, &spec).unwrap(), None);
}

/// A pin whose paths are gone is built again, and must give the same paths: a flake's, and an
/// expression's.
#[test]
fn nix_pins_that_give_something_else() {
    if !nix_ok("nix_pins_that_give_something_else") {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::init(&tmp.path().join("store"), InitOptions::default()).unwrap();
    let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
    let gone = Value::Array(vec![Value::str(format!(
        "/nix/store/{}-gone",
        "0".repeat(32)
    ))]);
    let repin = |lock: &mut LockFile, key: &Value| {
        let Value::Object(mut pin) = lock.get(key).unwrap().pin.clone() else {
            panic!()
        };
        pin.insert("paths".into(), gone.clone());
        lock.pin(key, Value::Object(pin), None);
    };

    let flake = test_flake(&tmp.path().join("flake"), "pinned");
    let spec = NixSpec::attr(&flake, Some("msg"));
    let r = resolve(&store, &mut lock, &spec, None).unwrap();
    repin(&mut lock, &spec.value());
    let err = resolve(&store, &mut lock, &spec, None).unwrap_err();
    assert!(
        matches!(err.current_context(), nix::NixError::PinMismatch { got, .. } if *got == r.paths),
        "{err}"
    );

    let expr = nix::ExprSpec {
        expr: "_: builtins.toFile \"t\" \"text\"".into(),
        inputs: BTreeMap::new(),
    };
    assert_eq!(nix::planned_expr(&lock, &expr).unwrap(), None);
    let r = nix::resolve_expr(&store, &mut lock, &expr, None).unwrap();
    assert_eq!(r.how, How::Resolved);
    assert_eq!(
        nix::planned_expr(&lock, &expr).unwrap(),
        Some(r.paths.clone())
    );
    repin(&mut lock, &expr.value());
    let err = nix::resolve_expr(&store, &mut lock, &expr, None).unwrap_err();
    assert!(
        matches!(err.current_context(), nix::NixError::ExprPinMismatch { got, .. } if *got == r.paths),
        "{err}"
    );
}

#[test]
fn nix_stale_flake_lock_names_the_changes() {
    if !nix_ok("nix_stale_flake_lock_names_the_changes")
        || !scoped("nix_stale_flake_lock_names_the_changes")
    {
        return;
    }
    let e = env();
    let dir = e._tmp.path().join("flake");
    let flake = test_flake(&dir, "x");
    // Its input `bb` is no longer in the lock file: not re-locked, an error that keeps
    // Nix's own message and adds what Nix would change.
    fs::remove_file(dir.join("flake.lock")).unwrap();
    let mut lock = LockFile::load(&e._tmp.path().join("xin.lock")).unwrap();
    let spec = NixSpec::attr(&flake, None);
    let err = resolve(&e.store, &mut lock, &spec, None)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("requires lock file changes but they're not allowed"),
        "{err}"
    );
    assert!(
        err.contains("flake.lock is missing or stale") && err.contains("• Added input 'bb'"),
        "{err}"
    );
    assert!(
        !dir.join("flake.lock").exists(),
        "the probe doesn't write the lock file"
    );
    assert!(
        lock.get(&spec.value()).is_none(),
        "a failed resolve pins nothing"
    );
}

#[test]
fn nix_base_environment() {
    if !nix_ok("nix_base_environment") || !scoped("nix_base_environment") {
        return;
    }
    let e = env();
    let flake = test_flake(&e._tmp.path().join("flake"), "unused");
    let mut lock = LockFile::load(&e._tmp.path().join("xin.lock")).unwrap();
    let base = resolve(
        &e.store,
        &mut lock,
        &NixSpec::attr(&flake, Some("base")),
        None,
    )
    .unwrap()
    .paths[0]
        .clone();
    let mut job = sh(
        &e,
        "echo $PATH > path; ls /bin/sh /xin-base > ls 2>&1 || true",
        &[],
        &["out"],
    );
    job.base = base.clone().into();
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let out = built(&o).0["out"];
    assert_eq!(read_out(&e, &out, "path"), format!("{base}/bin\n"));
    let ls = read_out(&e, &out, "ls");
    assert!(
        ls.contains("/bin/sh") && ls.contains("/xin-base: No such file"),
        "{ls}"
    );
}

/// A job with a prelude (D-91), run cold: the runner runs the prelude and then the body in
/// one interpreter's `__main__`, each with its own `sys.argv` and `__file__`; a traceback names
/// the job's files, not the runner.
#[test]
fn prelude_runs_cold() {
    use xin_sandbox::fork::{Fork, Part};
    if !nix_ok("prelude_runs_cold") || !scoped("prelude_runs_cold") {
        return;
    }
    let Some(python) = std::env::var("PYO3_PYTHON")
        .ok()
        .filter(|p| p.starts_with("/nix/store/"))
    else {
        eprintln!("prelude_runs_cold: skipped (needs PYO3_PYTHON in /nix/store)");
        return;
    };
    let e = env();
    let py = NixPath::new(&python.split('/').take(4).collect::<Vec<_>>().join("/")).unwrap();
    nix::import_rooted(&e.store, std::slice::from_ref(&py)).unwrap();
    let job = |body: &str| {
        let fork = Fork {
            host: "h".into(),
            lang: "python".into(),
            interpreter: "$in_py/bin/python3".into(),
            prelude: vec![Part::Text(
                "import sys\nseen = sys.argv[:]\nX = 41\n".into(),
            )],
            body: Part::Text(body.into()),
            args: true,
            inputs: vec!["py".into()],
            env: vec![],
        };
        let mut job = sh(&e, &fork.script(true), &[], &["out"]);
        job.inputs.insert("py".into(), Input::one(py.clone()));
        // D-134: the arguments follow the script's `$0`.
        job.argv = with_args(&fork.script(true), [b"a".to_vec(), b"b".to_vec()]);
        job
    };
    let ok = job(
        "import sys\nwith open('out.txt', 'w') as f:\n    print(X + 1, seen, sys.argv, __name__, __file__, file=f)\n",
    );
    let o = run_build(&e.store, &e.sup, &ok, &Hints::default()).unwrap();
    let out = built(&o).0["out"];
    assert_eq!(
        read_out(&e, &out, "out.txt"),
        "42 ['/tmp/xin-prelude-1.py'] ['/tmp/xin-script.py', 'a', 'b'] __main__ /tmp/xin-script.py\n"
    );

    let o = run_build(
        &e.store,
        &e.sup,
        &job("x = X\nraise ValueError('boom')\n"),
        &Hints::default(),
    )
    .unwrap();
    assert_eq!(o.status, Status::Failed(Failure::Exit(1)));
    let err = log(&e, &o.stderr);
    assert!(
        err.contains("File \"/tmp/xin-script.py\", line 2") && err.contains("ValueError: boom"),
        "{err}"
    );
    assert!(!err.contains("xin-run.py"), "{err}");
}

/// A fork host (D-91): jobs forked from it come out byte-identical to their cold runs (the
/// output records what a job sees: its root, `/tmp`, cwd, environment, user, hostname, inputs,
/// and what the prelude left); a prelude that leaves a thread running makes the host unsafe,
/// and its jobs run cold.
#[test]
fn fork_host_runs_jobs_as_cold() {
    use std::sync::Arc;
    use xin_sandbox::fork::{Fork, HostSpec, Part};
    use xin_sandbox::host::{Host, Phase, known_unsafe};
    if !nix_ok("fork_host_runs_jobs_as_cold") || !scoped("fork_host_runs_jobs_as_cold") {
        return;
    }
    let Some(python) = std::env::var("PYO3_PYTHON")
        .ok()
        .filter(|p| p.starts_with("/nix/store/"))
    else {
        eprintln!("fork_host_runs_jobs_as_cold: skipped (needs PYO3_PYTHON in /nix/store)");
        return;
    };
    let e = env();
    let py = NixPath::new(&python.split('/').take(4).collect::<Vec<_>>().join("/")).unwrap();
    nix::import_rooted(&e.store, std::slice::from_ref(&py)).unwrap();
    let data = |text: &str| {
        let o = run_build(
            &e.store,
            &e.sup,
            &sh(&e, &format!("printf '{text}' > d"), &[], &["out"]),
            &Hints::default(),
        )
        .unwrap();
        built(&o).0["out"]
    };
    let (index, reads1, reads2) = (data("index"), data("r1"), data("r2"));
    let prelude = "import json, os\nINDEX = open(json.load(open('/etc/xin/inputs.json'))['index']['path'] + '/d').read()\n";
    let body = r#"import json, os, socket, sys
J = json.load(open('/etc/xin/inputs.json'))
ROOT = os.environ['XIN_ROOT'].rsplit('/', 1)[0]
seen = {
    'index': INDEX,
    'reads': open(J['reads']['path'] + '/d').read(),
    'argv': sys.argv, 'cwd': os.getcwd(), 'uid': os.getuid(), 'host': socket.gethostname(),
    'root': sorted('<root>' if n == ROOT[1:] else n for n in os.listdir('/')), 'tmp': sorted(os.listdir('/tmp')),
    'objects': sorted(os.listdir(os.environ['XIN_ROOT'])),
    'env': {k: v for k, v in sorted(os.environ.items())},
    'caps': [l for l in open('/proc/self/status') if l.startswith(('CapEff', 'CapPrm', 'NoNewPrivs'))],
}
with open('seen.json', 'w') as f:
    f.write(json.dumps(seen, indent=1, sort_keys=True).replace(ROOT, '<root>'))
"#;
    let job = |prelude: &str, reads: Oh| {
        let fork = Fork {
            host: "h".into(),
            lang: "python".into(),
            interpreter: "$in_py/bin/python3".into(),
            prelude: vec![Part::Text(prelude.into())],
            body: Part::Text(body.into()),
            args: true,
            inputs: vec!["index".into(), "py".into()],
            env: vec![],
        };
        let mut job = sh(
            &e,
            &fork.script(true),
            &[("index", index), ("reads", reads)],
            &["out"],
        );
        job.inputs.insert("py".into(), Input::one(py.clone()));
        let reads = Arg(vec![ArgPart::Input {
            name: "reads".into(),
            sub: None,
        }]);
        let args = reads
            .resolve(&job.inputs)
            .into_iter()
            .chain([b"x".to_vec()]);
        job.argv = with_args(&fork.script(true), args);
        (job, fork)
    };
    let hint = |fork: &Fork, host: Option<Arc<Host>>| Hints {
        fork: Some(ForkHint {
            fork: fork.clone(),
            host,
            cold: None,
        }),
        ..Hints::default()
    };

    // Cold first: the reference.
    let (job1, fork) = job(prelude, reads1);
    let cold = run_build(&e.store, &e.sup, &job1, &hint(&fork, None)).unwrap();
    let cold_out = built(&cold).0["out"];
    assert_eq!(cold.fork.as_deref(), Some("cold: no host"));

    let spec = HostSpec::of(&job1, &fork, 0);
    let host = Arc::new(Host::start(&e.store, &e.sup, spec, &Limits::default()).unwrap());
    assert_eq!(
        host.wait_ready(Duration::from_secs(30)),
        Phase::Ready,
        "{:?}",
        host.phase()
    );

    assert!(host.ready_after().is_some_and(|d| d > Duration::ZERO));
    assert!(host.memory_bytes() > 1 << 20, "{}", host.memory_bytes());

    // Forked: the same output (claimed as the same), for this job and another one.
    let forked = run_build(&e.store, &e.sup, &job1, &hint(&fork, Some(host.clone()))).unwrap();
    assert_eq!(
        forked.fork.as_deref(),
        Some("forked"),
        "{}",
        log(&e, &forked.stderr)
    );
    let (outs, claim) = built(&forked);
    if outs["out"] != cold_out {
        let (c, f) = (
            read_out(&e, &cold_out, "seen.json"),
            read_out(&e, &outs["out"], "seen.json"),
        );
        let diff: Vec<String> = c
            .lines()
            .zip(f.lines())
            .filter(|(a, b)| a != b)
            .map(|(a, b)| format!("cold:   {a}\nforked: {b}"))
            .collect();
        panic!("forked and cold differ:\n{}", diff.join("\n"));
    }
    assert!(matches!(claim, ClaimOutcome::Same), "{claim:?}");
    let seen = read_out(&e, &cold_out, "seen.json");
    assert!(
        seen.contains("\"index\": \"index\"") && seen.contains("\"reads\": \"r1\""),
        "{seen}"
    );
    assert!(
        seen.contains(r"CapEff:\t0000000000000000") && seen.contains(r"NoNewPrivs:\t1"),
        "{seen}"
    );

    let (job2, fork2) = job(prelude, reads2);
    let o = run_build(&e.store, &e.sup, &job2, &hint(&fork2, Some(host.clone()))).unwrap();
    assert_eq!(o.fork.as_deref(), Some("forked"));
    assert!(read_out(&e, &built(&o).0["out"], "seen.json").contains("\"reads\": \"r2\""));

    // A failing body: its exit code and traceback, as cold.
    let (mut bad, mut badfork) = job(prelude, reads1);
    badfork.body = Part::Text("x = 1\nraise ValueError('boom')\n".into());
    bad.argv[exec::SCRIPT_PREFIX.len()] = badfork.script(true).into_bytes();
    let o = run_build(&e.store, &e.sup, &bad, &hint(&badfork, Some(host.clone()))).unwrap();
    assert_eq!(o.fork.as_deref(), Some("forked"));
    assert_eq!(o.status, Status::Failed(Failure::Exit(1)));
    assert!(
        log(&e, &o.stderr).contains("File \"/tmp/xin-script.py\", line 2"),
        "{}",
        log(&e, &o.stderr)
    );

    // A forked job that deadlocks: the host forks no more, and the job runs cold, where it
    // deadlocks again: its own deadlock.
    let (mut stuck, mut stuckfork) = job(prelude, reads1);
    stuckfork.body =
        Part::Text("import threading\nl = threading.Lock()\nl.acquire()\nl.acquire()\n".into());
    stuck.argv[exec::SCRIPT_PREFIX.len()] = stuckfork.script(true).into_bytes();
    let o = run_build(
        &e.store,
        &e.sup,
        &stuck,
        &Hints {
            deadlock_after: Some(Duration::from_millis(400)),
            ..hint(&stuckfork, Some(host.clone()))
        },
    )
    .unwrap();
    assert!(
        matches!(o.status, Status::Failed(Failure::Deadlock(_))),
        "{:?}",
        o.status
    );
    assert_eq!(
        o.fork.as_deref(),
        Some("cold: it deadlocked in the fork host")
    );
    assert!(matches!(host.phase(), Phase::Unsafe(_)));

    let rec = host.stop(&e.store).unwrap();
    assert_eq!(rec.outcome, Phase::Unsafe("a forked job deadlocked".into()));
    assert_eq!(rec.forked, 4);
    assert!(rec.ready_after.is_some());
    let x = fs::read_to_string(e.store.root().join(&rec.record)).unwrap();
    assert!(
        x.contains("\"kind\": \"fork-host\"") && x.contains("\"forked\": 4"),
        "{x}"
    );
    // That was the job's doing: another host of this prelude may be started.
    assert!(x.contains("\"status\": \"poisoned\""), "{x}");
    assert_eq!(known_unsafe(&e.store, &host.identity()).unwrap(), None);

    // A prelude that leaves a thread running: the host is unsafe, the job runs cold.
    let threads = "import threading, time\nthreading.Thread(target=time.sleep, args=(60,), name='stray', daemon=True).start()\n";
    let (job3, fork3) = job(&format!("{prelude}{threads}"), reads1);
    let host = Arc::new(
        Host::start(
            &e.store,
            &e.sup,
            HostSpec::of(&job3, &fork3, 0),
            &Limits::default(),
        )
        .unwrap(),
    );
    let phase = host.wait_ready(Duration::from_secs(30));
    assert!(
        matches!(&phase, Phase::Unsafe(w) if w.contains("stray")),
        "{phase:?}"
    );
    let o = run_build(&e.store, &e.sup, &job3, &hint(&fork3, Some(host.clone()))).unwrap();
    assert!(
        o.fork.as_deref().is_some_and(|f| f.starts_with("cold: ")),
        "{:?}",
        o.fork
    );
    assert!(
        matches!(o.status, Status::Built { .. }),
        "{}",
        log(&e, &o.stderr)
    );
    // The prelude's fault, so remembered: no host of it is started again.
    host.stop(&e.store).unwrap();
    let why = known_unsafe(&e.store, &host.identity()).unwrap();
    assert!(why.as_ref().is_some_and(|w| w.contains("stray")), "{why:?}");

    // A prelude that fails: the host is gone, and its log says why.
    let (job4, fork4) = job("raise ValueError('no such index')\n", reads1);
    let spec = HostSpec::of(&job4, &fork4, 0);
    let host = Host::start(&e.store, &e.sup, spec, &Limits::default()).unwrap();
    let phase = host.wait_ready(Duration::from_secs(30));
    assert!(matches!(phase, Phase::Gone(_)), "{phase:?}");
    assert!(
        host.stderr().contains("no such index"),
        "{:?}",
        host.stderr()
    );
    host.stop(&e.store).unwrap();
    assert_eq!(known_unsafe(&e.store, &host.identity()).unwrap(), None);
}

#[test]
fn nix_paths_must_be_imported() {
    if !nix_ok("nix_paths_must_be_imported") || !scoped("nix_paths_must_be_imported") {
        return;
    }
    let e = env();
    // XIN_BOOTSTRAP's own store path exists on the host, but was never imported here.
    let bb = PathBuf::from(std::env::var("XIN_BOOTSTRAP").unwrap());
    let p = NixPath::new(bb.parent().unwrap().parent().unwrap().to_str().unwrap()).unwrap();
    let job = nix_job(&e, "true", &[("bb", &p)]);
    let err = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap_err();
    assert!(err.to_string().contains("not imported"), "{err}");
}

/// A placed job (D-43): its outputs, what they reference (objects and Nix paths) and the
/// claim end up in the target store; the project store gets stubs.
#[test]
fn placed_build_brings_its_runtime_closure() {
    if !nix_ok("placed_build_brings_its_runtime_closure")
        || !scoped("placed_build_brings_its_runtime_closure")
    {
        return;
    }
    let e = env();
    let target = Store::init(
        &e._tmp.path().join("lab"),
        InitOptions {
            shared: true,
            ..Default::default()
        },
    )
    .unwrap();
    let flake = test_flake(&e._tmp.path().join("flake"), "placed");
    let mut lock = LockFile::load(&e._tmp.path().join("xin.lock")).unwrap();
    let greet = resolve(&e.store, &mut lock, &NixSpec::attr(&flake, None), None)
        .unwrap()
        .paths[0]
        .clone();
    let up = run_build(
        &e.store,
        &e.sup,
        &sh(&e, "echo up > f", &[], &["out"]),
        &Hints::default(),
    )
    .unwrap();
    let up = built(&up).0["out"];
    let mut job = nix_job(
        &e,
        "greet > said; echo $in_greet > where; echo $in_up > up",
        &[("greet", &greet)],
    );
    job.inputs.insert("up".into(), Input::one(up));
    let o = run_build_into(&e.store, &target, &e.sup, &job, &Hints::default()).unwrap();
    let out = built(&o).0["out"];

    assert!(
        target.has_object(&out) && target.has_object(&up),
        "the output and what it references"
    );
    assert!(!target.has_object(&e.base), "the build closure stays home");
    assert!(target.nix_available(&greet));
    assert!(
        target
            .root()
            .join("roots/nix")
            .join(greet.basename())
            .exists()
    );
    assert_eq!(target.lookup(&o.ih).unwrap().unwrap().outputs["out"], out);
    assert!(e.store.is_glue(&out) && e.store.lookup(&o.ih).unwrap().is_none());
    assert_eq!(read_out(&e, &out, "said"), "placed\n");
}

/// Nix records where a root link *is*: after the store moves, `xin store attach` registers it again.
#[test]
fn nix_roots_are_reregistered_after_a_move() {
    if !nix_ok("nix_roots_are_reregistered_after_a_move") {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::init(&tmp.path().join("store"), InitOptions::default()).unwrap();
    let bb = PathBuf::from(std::env::var("XIN_BOOTSTRAP").unwrap());
    let p = NixPath::new(bb.parent().unwrap().parent().unwrap().to_str().unwrap()).unwrap();
    nix::import_rooted(&store, std::slice::from_ref(&p)).unwrap();
    assert_eq!(
        nix::reregister_roots(&store).unwrap(),
        Vec::<NixPath>::new(),
        "registered where it is"
    );
    drop(store);

    fs::rename(tmp.path().join("store"), tmp.path().join("moved")).unwrap();
    let store = Store::open(&tmp.path().join("moved"), None).unwrap();
    assert_eq!(nix::reregister_roots(&store).unwrap(), vec![p.clone()]);
    assert_eq!(
        nix::reregister_roots(&store).unwrap(),
        Vec::<NixPath>::new()
    );
    assert_eq!(
        fs::read_link(store.root().join("roots/nix").join(p.basename())).unwrap(),
        p.as_path()
    );
}

/// The real thing: tools and a base environment from pinned nixpkgs.
#[test]
#[ignore = "needs network or a warm Nix cache, evaluates nixpkgs (~1 min)"]
fn nix_from_nixpkgs() {
    if !nix_ok("nix_from_nixpkgs") || !scoped("nix_from_nixpkgs") {
        return;
    }
    let e = env();
    let nixpkgs = "github:NixOS/nixpkgs/6aee2eedcd705cc9d95d35c676d38b533ef8ac0b";
    let mut lock = LockFile::load(&e._tmp.path().join("xin.lock")).unwrap();
    let base = NixSpec::expr(
        nixpkgs,
        "pkgs: pkgs.buildEnv { name = \"xin-base\"; paths = [ pkgs.bashInteractive pkgs.coreutils ]; }",
    );
    let base = resolve(&e.store, &mut lock, &base, None).unwrap().paths[0].clone();
    let hello = resolve(
        &e.store,
        &mut lock,
        &NixSpec::attr(nixpkgs, Some("hello")),
        None,
    )
    .unwrap()
    .paths[0]
        .clone();
    let mut job = nix_job(
        &e,
        "hello > said; bash --version | head -1 > bash",
        &[("hello", &hello)],
    );
    job.base = base.into();
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let out = built(&o).0["out"];
    assert_eq!(read_out(&e, &out, "said"), "Hello, world!\n");
    assert!(read_out(&e, &out, "bash").starts_with("GNU bash"));
}

fn json(s: &str) -> Value {
    Value::decode_lenient(s.as_bytes()).unwrap()
}

#[test]
fn traced_execution_records_what_was_used() {
    if !scoped("traced_execution_records_what_was_used") {
        return;
    }
    let e = env();
    let make = |content: &str| {
        let o = run_build(
            &e.store,
            &e.sup,
            &sh(
                &e,
                &format!("echo {content} > f; echo {content} > g"),
                &[],
                &["out"],
            ),
            &Hints::default(),
        )
        .unwrap();
        built(&o).0["out"]
    };
    let [used, listed, statted, probed, linked, unused] =
        ["used", "listed", "statted", "probed", "linked", "unused"].map(make);
    // `linked` is reached through a symlink in /tmp: it counts for its target.
    let job = sh(
        &e,
        "cat $in_used/f > copy; cat $in_used/missing 2>/dev/null || true; ls $in_listed > /dev/null; \
         test -e $in_statted/g; test -e $in_probed/nothing/deeper || true; \
         ln -s $PWD/$in_linked/g /tmp/lnk; cat /tmp/lnk >> copy",
        &[
            ("used", used),
            ("listed", listed),
            ("statted", statted),
            ("probed", probed),
            ("linked", linked),
            ("unused", unused),
        ],
        &["out"],
    );
    // Untraced: `accessed` is null.
    let plain = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let rec = |o: &Outcome| {
        let Value::Object(m) =
            Value::decode_lenient(&fs::read(e.store.root().join(&o.record)).unwrap()).unwrap()
        else {
            panic!()
        };
        m["accessed"].clone()
    };
    assert_eq!(rec(&plain), Value::Null);

    let traced = run_build(
        &e.store,
        &e.sup,
        &job,
        &Hints {
            trace: true,
            ..Hints::default()
        },
    )
    .unwrap();
    assert_eq!(
        built(&traced),
        (built(&plain).0, &ClaimOutcome::Same),
        "tracing doesn't change the result"
    );
    let Value::Object(acc) = rec(&traced) else {
        panic!("no accessed: {:?}", rec(&traced))
    };
    assert_eq!(acc["method"], Value::str("seccomp-notify-2"));
    let Value::Object(objects) = &acc["objects"] else {
        panic!()
    };
    // (opened paths, number only looked up); None: not used at all.
    let used_how = |id: &Oh| -> Option<(Vec<String>, i64)> {
        let Value::Object(o) = objects.get(&id.to_string())? else {
            panic!()
        };
        let Value::Array(a) = &o["paths"] else {
            panic!()
        };
        let Value::Int(n) = o["looked_up"] else {
            panic!()
        };
        Some((
            a.iter()
                .map(|p| String::from_utf8(p.as_bytes().unwrap()).unwrap())
                .collect(),
            n,
        ))
    };
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    // A missing file is looked up: in its nearest existing directory.
    assert_eq!(used_how(&used), Some((s(&["f"]), 1)));
    // ls opens the directory and lstats its entries.
    assert_eq!(used_how(&listed), Some((s(&[""]), 2)));
    assert_eq!(used_how(&statted), Some((s(&[]), 1)));
    assert_eq!(used_how(&probed), Some((s(&[]), 1)));
    assert_eq!(used_how(&linked), Some((s(&["g"]), 0)));
    assert_eq!(used_how(&unused), None);
    // The shell and its applets come from the base environment, by exec.
    assert!(
        used_how(&e.base)
            .unwrap()
            .0
            .contains(&"bin/busybox".to_string()),
        "{:?}",
        used_how(&e.base)
    );
    assert!(matches!(acc["calls"], Value::Int(n) if n > 3));
}

/// A look at a link itself (`AT_SYMLINK_NOFOLLOW`, `lstat`) isn't a look at what it leads to.
#[test]
fn a_trace_tells_a_link_from_its_target() {
    if !scoped("a_trace_tells_a_link_from_its_target") {
        return;
    }
    let e = env();
    let make = |name: &str| {
        let script = format!("mkdir out; cd out; echo {name} > f; ln -s f l");
        let o = run_build(
            &e.store,
            &e.sup,
            &sh(&e, &script, &[], &["out"]),
            &Hints::default(),
        )
        .unwrap();
        built(&o).0["out"]
    };
    let [link, target] = ["link", "target"].map(make);
    let job = sh(
        &e,
        "test -L $in_link/out/l; test -e $in_link/out/f; \
         test -e $in_target/out/l; test -e $in_target/out/f; echo > done",
        &[("link", link), ("target", target)],
        &["out"],
    );
    let hints = Hints {
        trace: true,
        ..Hints::default()
    };
    let o = run_build(&e.store, &e.sup, &job, &hints).unwrap();
    let record = fs::read(e.store.root().join(&o.record)).unwrap();
    let rec = Value::decode_lenient(&record).unwrap();
    let looked_up = |id: &Oh| {
        ["accessed", "objects", &id.to_string(), "looked_up"]
            .iter()
            .fold(rec.clone(), |v, key| {
                let Value::Object(mut m) = v else {
                    panic!("{key} in {v:?}")
                };
                m.remove(*key).unwrap_or_else(|| panic!("no {key}"))
            })
    };
    assert_eq!(looked_up(&link), Value::Int(2), "the link and the file");
    assert_eq!(looked_up(&target), Value::Int(1), "the file, twice");
}

#[test]
fn big_lists_and_scripts() {
    // D-71: a list too big for one environment variable is refused with a reason; with
    // `list_env: false` it is only in $XIN_INPUTS. A script longer than a command line
    // argument runs from /etc/xin/script.
    if !scoped("big_lists_and_scripts") {
        return;
    }
    let e = env();
    let one = run_build(
        &e.store,
        &e.sup,
        &sh(&e, "echo 1 > n.txt", &[], &["out"]),
        &Hints::default(),
    )
    .unwrap();
    let one = built(&one).0["out"];
    let padding = format!("# {}\n", "x".repeat(200 * 1024)); // more than 128 KiB of script
    let script = format!(
        "{padding}grep -c '\"path\"' \"$XIN_INPUTS\" > count; test -z \"${{in_many+set}}\"; echo \"$0\" > zero\n"
    );
    let mut job = sh(&e, "", &[], &["out"]);
    job.argv = [
        b"/bin/sh".as_slice(),
        b"-e",
        b"-o",
        b"pipefail",
        b"-c",
        script.as_bytes(),
    ]
    .iter()
    .map(|a| a.to_vec())
    .collect();
    job.inputs = [("many".to_string(), Input::List(vec![one.into(); 2000]))].into();

    let err = run_build(&e.store, &e.sup, &job, &Hints::default())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("input many") && err.contains("list_env=False"),
        "{err}"
    );

    job.list_env = false;
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let outs = built(&o).0;
    assert_eq!(read_out(&e, &outs["out"], "count"), "2000\n");
    assert_eq!(read_out(&e, &outs["out"], "zero"), "/etc/xin/script\n");
    // The recipe says so, and only then: older recipes keep their IH.
    assert_eq!(
        BuildJob::from_recipe(&e.store.recipe(&o.ih).unwrap().unwrap()).unwrap(),
        job
    );
    let Value::Object(m) = sh(&e, "true", &[], &["out"]).recipe() else {
        panic!()
    };
    assert!(!m.contains_key("list_env"));
}

/// A one-shot HTTP server on the host's loopback: answers every request with `body`.
fn serve(body: &'static str) -> u16 {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { return };
            let mut buf = [0u8; 4096];
            let _ = c.read(&mut buf);
            let _ = write!(
                c,
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

#[test]
fn netbuild_has_network_and_is_identified_by_its_output() {
    if !scoped("netbuild_has_network_and_is_identified_by_its_output") {
        return;
    }
    let e = env();
    let port = serve("resolved");
    let script = format!("wget -q -O got http://127.0.0.1:{port}/");
    // A build has no network.
    let o = run_build(
        &e.store,
        &e.sup,
        &sh(&e, &script, &[], &["out"]),
        &Hints::default(),
    )
    .unwrap();
    assert!(
        matches!(o.status, Status::Failed(Failure::Exit(_))),
        "{:?}",
        o.status
    );

    let job = BuildJob {
        kind: xin_sandbox::JobKind::Netbuild,
        ..sh(&e, &script, &[], &["out"])
    };
    let recipe_ih = job.recipe().encode_with_id::<xin_store::Ih>().1;
    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let (outputs, _) = built(&o);
    let oh = outputs["out"];
    assert_eq!(
        fs::read_to_string(e.store.object_path(&oh).join("got")).unwrap(),
        "resolved"
    );
    // Identified by its output (D-83), not by its recipe.
    assert_eq!(o.ih, xin_sandbox::JobKind::Netbuild.ih(&oh));
    assert_ne!(o.ih, recipe_ih);
    assert_eq!(e.store.lookup(&o.ih).unwrap().unwrap().outputs["out"], oh);
    assert!(e.store.lookup(&recipe_ih).unwrap().is_none());

    // The expected output: the same is fine, another one is a mismatch.
    let again = run_build(
        &e.store,
        &e.sup,
        &job,
        &Hints {
            expected: Some(oh),
            ..Hints::default()
        },
    )
    .unwrap();
    assert_eq!(built(&again).0["out"], oh);
    let other = Oh::new(xin_store::Digest::of(b"other"));
    let o = run_build(
        &e.store,
        &e.sup,
        &job,
        &Hints {
            expected: Some(other),
            ..Hints::default()
        },
    )
    .unwrap();
    assert_eq!(
        o.status,
        Status::Failed(Failure::Mismatch {
            expected: other,
            got: oh
        })
    );
    assert_eq!(o.ih, xin_sandbox::JobKind::Netbuild.ih(&other));
}

#[test]
fn netbuild_secrets_are_files_kept_out_of_logs_records_and_outputs() {
    if !scoped("netbuild_secrets_are_files_kept_out_of_logs_records_and_outputs") {
        return;
    }
    // D-97: a secrets file of this test's own, its value from a variable it names. Only this
    // test runs in this process. SAFETY: no other thread reads the environment yet.
    let conf = tempfile::tempdir().unwrap();
    let file = conf.path().join("secrets.toml");
    fs::write(&file, "[tok]\nenv = \"TEST_TOKEN\"\n").unwrap();
    fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    unsafe {
        std::env::set_var("XIN_SECRETS_FILE", &file);
        std::env::set_var("TEST_TOKEN", "s3cr3t-value-42");
    }
    let e = env();
    let net = |script: &str| BuildJob {
        kind: xin_sandbox::JobKind::Netbuild,
        secrets: ["tok".to_string()].into(),
        ..sh(&e, script, &[], &["out"])
    };
    // A read-only file, the only open descriptors are the usual ones, and the log has the name.
    let o = run_build(
        &e.store,
        &e.sup,
        &net("test \"$(cat /run/secrets/tok)\" = s3cr3t-value-42\n\
             ! echo x 2>/dev/null > /run/secrets/tok\n\
             echo \"token is $(cat /run/secrets/tok)\"\n\
             echo 'Authorization: Basic dXNlcjpzM2NyM3QtdmFsdWUtNDI=' >&2\n\
             ls /proc/self/fd > /tmp/fds; grep -vx '[0-3]' /tmp/fds >&2 && exit 9\n\
             echo ok > done"),
        &Hints::default(),
    )
    .unwrap();
    built(&o);
    assert_eq!(log(&e, &o.stdout), "token is [secret tok]\n");
    // `Basic` of `user:<secret>`: the characters that also encode the user name or the
    // padding stay.
    assert_eq!(
        log(&e, &o.stderr),
        "Authorization: Basic dXNlcjp[secret tok]I=\n"
    );
    let rec = String::from_utf8(fs::read(e.store.root().join(&o.record)).unwrap()).unwrap();
    assert!(rec.contains("\"secrets\": [\n    \"tok\"\n  ]"), "{rec}");
    assert!(!rec.contains("s3cr3t"), "{rec}");

    // In an output it fails the job, says which secret but not its value, and isn't kept.
    let o = run_build(
        &e.store,
        &e.sup,
        &net("cat /run/secrets/tok > leaked; echo done"),
        &Hints::default(),
    )
    .unwrap();
    match &o.status {
        Status::Failed(Failure::Commit(m)) => {
            assert!(m.contains("secret tok") && !m.contains("s3cr3t"), "{m}")
        }
        s => panic!("{s:?}"),
    }
    assert_eq!(o.failed, None);
    let rec = String::from_utf8(fs::read(e.store.root().join(&o.record)).unwrap()).unwrap();
    assert!(
        rec.contains("[secret tok]") && !rec.contains("s3cr3t"),
        "{rec}"
    );
    // A failure that left no secret behind is kept as usual.
    let o = run_build(
        &e.store,
        &e.sup,
        &net("echo partial > p; exit 3"),
        &Hints::default(),
    )
    .unwrap();
    assert!(o.failed.is_some(), "{:?}", o.failed);

    // A secret nobody set: the job doesn't run, and the error says where to set it.
    let missing = BuildJob {
        secrets: ["not-there".to_string()].into(),
        ..net("true")
    };
    let err = run_build(&e.store, &e.sup, &missing, &Hints::default())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("secret \"not-there\" is not set: add a [not-there] table to")
            && err.contains("secrets.toml"),
        "{err}"
    );
    // Only netbuilds take secrets.
    let build = BuildJob {
        kind: xin_sandbox::JobKind::Build,
        ..net("true")
    };
    let err = run_build(&e.store, &e.sup, &build, &Hints::default())
        .unwrap_err()
        .to_string();
    assert!(err.contains("only a netbuild takes secrets"), "{err}");
}

/// An extern (D-208) sees its inputs change where they are, in the job's sandbox and
/// environment; SIGTERM ends it, and the store has nothing of it.
#[test]
fn an_extern_sees_its_inputs_change() {
    if !scoped("an_extern_sees_its_inputs_change") {
        return;
    }
    let e = env();
    let src = e._tmp.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("text"), "one").unwrap();
    let doc = e.store.ingest(&src).unwrap().0;
    let mut job = sh(
        &e,
        "no command of an extern",
        &[("doc", doc)],
        &["out", "log"],
    );
    job.inputs
        .insert("figs".into(), Input::list([doc, doc].map(Ref::from)));
    job.env.insert("p_x".into(), b"var".to_vec());
    let spec = externs::Spec {
        job,
        watch: "trap 'echo bye; exit 3' TERM\n\
                echo \"$in_doc $in_figs $p_x $XIN_CORES\" > ../log/env\n\
                echo started >&2\n\
                while :; do cat $in_doc/text > text; sleep 0.02; done"
            .into(),
        memory_bytes: Some(64 << 20),
        pids: None,
        cores: 3,
    };
    let shape = spec.shape(&e.store).unwrap();
    let mirror = externs::Mirror::new(&e.store).unwrap();
    let entries: Vec<String> = spec
        .mirrored(&shape)
        .into_iter()
        .map(|(entry, oh)| {
            assert!(mirror.sync(&entry, &e.store.object_path(&oh)).unwrap());
            entry
        })
        .collect();
    assert_eq!(entries, ["doc", "figs.0", "figs.1"]);
    let out = |name: &str| e._tmp.path().join(name);
    let outputs = ["out", "log"].map(|n| {
        fs::create_dir(out(n)).unwrap();
        (n.to_owned(), out(n))
    });
    let (mut x, said) =
        externs::start(&e.store, &e.sup, &spec, &shape, &mirror, outputs.into()).unwrap();
    let has = |want: &str| {
        let start = std::time::Instant::now();
        while fs::read_to_string(out("out").join("text")).unwrap_or_default() != want {
            assert!(start.elapsed() < Duration::from_secs(20), "no {want:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    has("one");
    fs::write(src.join("text"), "another text").unwrap();
    assert!(mirror.sync("doc", &src).unwrap());
    has("another text");
    assert_eq!(x.ended().unwrap(), None);
    // Another object of an input is no other shape; another name for it is.
    let mut other = spec.clone();
    let doc2 = e.store.ingest(&src).unwrap().0;
    other.job.inputs.insert("doc".into(), Input::one(doc2));
    assert_eq!(other.shape(&e.store).unwrap(), shape);
    let input = other.job.inputs.remove("doc").unwrap();
    other.job.inputs.insert("text".into(), input);
    assert_ne!(other.shape(&e.store).unwrap(), shape);

    assert_eq!(x.end().unwrap().code(), Some(3));
    let said = std::io::read_to_string(said).unwrap();
    // (The shell may say what became of its `sleep`.)
    assert!(
        said.starts_with("started\n") && said.ends_with("bye\n"),
        "{said}"
    );
    assert_eq!(
        fs::read_to_string(out("log").join("env")).unwrap(),
        "../../_in/doc ../../_in/figs.0 ../../_in/figs.1 var 3\n"
    );
    let tmp_left = fs::read_dir(e.store.root().join("tmp")).unwrap().count();
    drop(mirror);
    assert!(fs::read_dir(e.store.root().join("tmp")).unwrap().count() <= tmp_left);
}

/// D-210: a job that names its CPU sees that one, whatever a check would show it, and its
/// recipe and record say so. Where it can't be shown, the job doesn't run.
#[test]
fn a_job_names_its_cpu() {
    if !scoped("a_job_names_its_cpu") {
        return;
    }
    let e = env();
    let program = e.store.put_bytes_object(&has_avx2()).unwrap();
    let script = "cat $in_p > /tmp/p; chmod +x /tmp/p; r=0; /tmp/p || r=$?; echo cpuid $r > f; \
                  grep -m1 'model name' /proc/cpuinfo >> f";
    let plain = sh(&e, script, &[("p", program)], &["out"]);
    let job = BuildJob {
        cpu: Some(cpu::Model::Nehalem),
        ..plain.clone()
    };
    assert_ne!(job.recipe(), plain.recipe());
    if cpu::Shown::Model(cpu::Model::Nehalem).check().is_err() {
        let e = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap_err();
        assert!(e.to_string().contains("it names its CPU (cpu=\"nehalem\")"));
        return;
    }
    for cpu in [None, Some(cpu::Shown::Level(cpu::Level::V3))] {
        let hints = Hints {
            cpu,
            limits: Limits {
                pids: Some(8),
                ..Limits::default()
            },
            ..Hints::default()
        };
        let o = run_build(&e.store, &e.sup, &job, &hints).unwrap();
        let (outs, _) = built(&o);
        assert_eq!(
            read_out(&e, &outs["out"], "f"),
            "cpuid 0\nmodel name\t: xin: nehalem\n"
        );
        let r = fs::read_to_string(e.store.root().join(&o.record)).unwrap();
        assert!(r.contains(r#""shown": "nehalem""#), "{r}");
    }
}

/// D-210: a fork host is shown the CPU its jobs name, by `CPUID` in the prelude and in the
/// forked body, neither of which starts a program.
#[test]
fn a_fork_host_is_shown_its_jobs_cpu() {
    use std::sync::Arc;
    use xin_sandbox::fork::{Fork, HostSpec, Part};
    use xin_sandbox::host::{Host, Phase};
    let name = "a_fork_host_is_shown_its_jobs_cpu";
    if !nix_ok(name) || !scoped(name) {
        return;
    }
    let python = std::env::var("PYO3_PYTHON").unwrap_or_default();
    if !python.starts_with("/nix/store/") || cpu::Shown::Model(cpu::Model::Nehalem).check().is_err()
    {
        eprintln!("{name}: skipped (needs PYO3_PYTHON in /nix/store, and `cpuid_fault`)");
        return;
    }
    let e = env();
    let py = NixPath::new(&python.split('/').take(4).collect::<Vec<_>>().join("/")).unwrap();
    nix::import_rooted(&e.store, std::slice::from_ref(&py)).unwrap();
    // CPUID leaf 1's eax: the signature. push rbx; mov eax, 1; cpuid; pop rbx; ret.
    let prelude = r#"import ctypes, mmap
code = mmap.mmap(-1, 4096, prot=7)
code.write(bytes.fromhex("53b8010000000fa25bc3"))
signature = ctypes.CFUNCTYPE(ctypes.c_uint)(ctypes.addressof(ctypes.c_char.from_buffer(code)))
HOST = signature()
"#;
    let body = r#"with open('f', 'w') as f:
    print(f"{HOST:x} {signature():x} {'xin: nehalem' in open('/proc/cpuinfo').read()}", file=f)
"#;
    let fork = Fork {
        host: "h".into(),
        lang: "python".into(),
        interpreter: "$in_py/bin/python3".into(),
        prelude: vec![Part::Text(prelude.into())],
        body: Part::Text(body.into()),
        args: false,
        inputs: vec!["py".into()],
        env: vec![],
    };
    let mut job = sh(&e, &fork.script(true), &[], &["out"]);
    job.inputs.insert("py".into(), Input::one(py));
    job.cpu = Some(cpu::Model::Nehalem);
    let spec = HostSpec::of(&job, &fork, 0);
    let host = Arc::new(Host::start(&e.store, &e.sup, spec, &Limits::default()).unwrap());
    assert_eq!(host.wait_ready(Duration::from_secs(30)), Phase::Ready);
    for (host, how) in [(Some(host.clone()), "forked"), (None, "cold: no host")] {
        let hints = Hints {
            fork: Some(ForkHint {
                fork: fork.clone(),
                host,
                cold: None,
            }),
            ..Hints::default()
        };
        let o = run_build(&e.store, &e.sup, &job, &hints).unwrap();
        assert_eq!(o.fork.as_deref(), Some(how), "{}", log(&e, &o.stderr));
        let (outs, _) = built(&o);
        assert_eq!(read_out(&e, &outs["out"], "f"), "106a5 106a5 True\n");
    }
    host.stop(&e.store).unwrap();
}

/// An extern (D-208) is shown the CPU its job names, and still ends by SIGTERM.
#[test]
fn an_extern_is_shown_its_jobs_cpu() {
    if !scoped("an_extern_is_shown_its_jobs_cpu") {
        return;
    }
    if cpu::Shown::Model(cpu::Model::Nehalem).check().is_err() {
        eprintln!("skipped: needs `cpuid_fault`");
        return;
    }
    let e = env();
    let program = e.store.put_bytes_object(&has_avx2()).unwrap();
    let mut job = sh(&e, "no command of an extern", &[("p", program)], &["out"]);
    job.cpu = Some(cpu::Model::Nehalem);
    let spec = externs::Spec {
        job,
        watch: "trap 'echo bye; exit 3' TERM\n\
                cat $in_p > /tmp/p; chmod +x /tmp/p; r=0; /tmp/p || r=$?\n\
                echo cpuid $r; grep -m1 'model name' /proc/cpuinfo; echo > started\n\
                while :; do sleep 0.02; done"
            .into(),
        memory_bytes: Some(64 << 20),
        pids: Some(8),
        cores: 1,
    };
    let shape = spec.shape(&e.store).unwrap();
    let mut plain = spec.clone();
    plain.job.cpu = None;
    assert_ne!(plain.shape(&e.store).unwrap(), shape);
    let mirror = externs::Mirror::new(&e.store).unwrap();
    for (entry, oh) in spec.mirrored(&shape) {
        mirror.sync(&entry, &e.store.object_path(&oh)).unwrap();
    }
    let out = e._tmp.path().join("out");
    fs::create_dir(&out).unwrap();
    let outputs = vec![("out".to_owned(), out.clone())];
    let (x, said) = externs::start(&e.store, &e.sup, &spec, &shape, &mirror, outputs).unwrap();
    let start = std::time::Instant::now();
    while !out.join("started").exists() {
        assert!(start.elapsed() < Duration::from_secs(20), "not started");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(x.end().unwrap().code(), Some(3));
    let said = std::io::read_to_string(said).unwrap();
    assert!(
        said.starts_with("cpuid 0\nmodel name\t: xin: nehalem\n") && said.ends_with("bye\n"),
        "{said}"
    );
}

/// A static program that exits with 1 if `CPUID` says that the CPU has AVX2, else with 0.
fn has_avx2() -> Vec<u8> {
    let code: &[u8] = &[
        0xb8, 7, 0, 0, 0, // mov eax, 7
        0x31, 0xc9, // xor ecx, ecx
        0x0f, 0xa2, // cpuid
        0xc1, 0xeb, 5, // shr ebx, 5
        0x83, 0xe3, 1, // and ebx, 1
        0x89, 0xdf, // mov edi, ebx
        0xb8, 60, 0, 0, 0, // mov eax, 60 (exit)
        0x0f, 0x05, // syscall
    ];
    let (base, headers) = (0x40_0000u64, 64 + 56);
    let size = headers + code.len() as u64;
    let mut elf = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
    // An executable, for x86-64.
    for x in [2u16, 62] {
        elf.extend(x.to_le_bytes());
    }
    elf.extend(1u32.to_le_bytes());
    // Entry, program headers, section headers.
    for x in [base + headers, 64, 0] {
        elf.extend(x.to_le_bytes());
    }
    elf.extend(0u32.to_le_bytes());
    for x in [64u16, 56, 1, 64, 0, 0] {
        elf.extend(x.to_le_bytes());
    }
    // One segment: the whole file, readable and executable.
    for x in [1u32, 5] {
        elf.extend(x.to_le_bytes());
    }
    for x in [0, base, base, size, size, 0x1000] {
        elf.extend(x.to_le_bytes());
    }
    elf.extend(code);
    elf
}

/// D-209: a job shown an older CPU sees it by `CPUID` and in `/proc/cpuinfo`, its record says
/// so, and its result is compared with the one from the whole CPU.
#[test]
fn a_job_is_shown_an_older_cpu() {
    if !scoped("a_job_is_shown_an_older_cpu") {
        return;
    }
    let v2 = cpu::Level::V2;
    if cpu::cpu().level <= Some(v2) || !cpu::can_mask() {
        eprintln!("skipped: this CPU has nothing to hide, or can't");
        return;
    }
    let e = env();
    let program = e.store.put_bytes_object(&has_avx2()).unwrap();
    // Copied: an object is a file without the executable bit.
    let script = "cat $in_p > /tmp/p; chmod +x /tmp/p; r=0; /tmp/p || r=$?; echo cpuid $r > f; \
                  if grep -q ' avx2 ' /proc/cpuinfo; then echo cpuinfo 1; else echo cpuinfo 0; fi >> f";
    let job = sh(&e, script, &[("p", program)], &["out"]);
    let cpu_of = |o: &Outcome| -> Value {
        let r = fs::read(e.store.root().join(&o.record)).unwrap();
        let Value::Object(mut r) = Value::decode_lenient(&r).unwrap() else {
            panic!("not an object");
        };
        r.remove("cpu").unwrap()
    };

    let o = run_build(&e.store, &e.sup, &job, &Hints::default()).unwrap();
    let (outs, _) = built(&o);
    assert_eq!(read_out(&e, &outs["out"], "f"), "cpuid 1\ncpuinfo 1\n");
    let Value::Object(c) = cpu_of(&o) else {
        panic!("not an object");
    };
    assert_eq!(c["shown"], Value::Null);
    assert_eq!(c["level"], Value::str(cpu::cpu().level.unwrap().as_str()));

    // Traced as well (D-57): the two tracers get along.
    let hints = Hints {
        cpu: Some(cpu::Shown::Level(v2)),
        trace: true,
        ..Hints::default()
    };
    let o = run_build(&e.store, &e.sup, &job, &hints).unwrap();
    let (outs, claim) = built(&o);
    assert_eq!(read_out(&e, &outs["out"], "f"), "cpuid 0\ncpuinfo 0\n");
    assert!(matches!(claim, ClaimOutcome::Conflict { .. }), "{claim:?}");
    let Value::Object(c) = cpu_of(&o) else {
        panic!("not an object");
    };
    assert_eq!(c["shown"], Value::str("x86-64-v2"));
    assert_eq!(c["level"], Value::str("x86-64-v2"));

    // Failures, cancelling and timeouts are as ever.
    let hints = Hints {
        cpu: Some(cpu::Shown::Level(v2)),
        timeout: Some(Duration::from_millis(500)),
        ..Hints::default()
    };
    for (script, failure) in [
        ("exit 4", Failure::Exit(4)),
        ("sleep 60", Failure::Timeout(Duration::from_millis(500))),
    ] {
        let o = run_build(&e.store, &e.sup, &sh(&e, script, &[], &["out"]), &hints).unwrap();
        assert!(
            matches!(&o.status, Status::Failed(f) if *f == failure),
            "{script}"
        );
    }
}
