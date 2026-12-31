//! Impure jobs (D-197) through the `xin` binary: run where the command line names them, inspected
//! with `xin job impure`.
//!
//! Needs bubblewrap, a delegated cgroup scope and `XIN_BOOTSTRAP` (a static busybox), as the
//! sandbox tests do: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not available.

mod common;

use std::path::Path;
use std::process::{Command, Stdio};

use common::{XIN, text, xin};
use fs_err as fs;
use xin_store::Value;

fn skip() -> bool {
    std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some()
}

/// `gpu/hits`, with holes and `extra` in its script; `gpu/file`, whose script is a file; `gpu/made`,
/// whose script a job makes; `table` uses the first.
fn impure_project(dir: &Path, extra: &str) {
    let bin = dir.join("base/bin");
    fs::create_dir_all(&bin).unwrap();
    if !bin.join("busybox").exists() {
        let busybox = std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP");
        fs::copy(busybox, bin.join("busybox")).unwrap();
        for a in ["sh", "echo", "cat", "head", "sleep"] {
            fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
        }
        fs::write(dir.join("run.sh"), "echo one > f\n").unwrap();
    }
    fs::write(
        dir.join("xinfile.py"),
        format!(
            r#"import xin

sh = xin.with_base(xin.ingest("base"))
hits = sh.impure("gpu/hits", script="{extra}[ -c /dev/kmsg ] && head -c 8 /dev/urandom > hits",
    host_paths="/dev/kms*", host_env=["TEST_GPU"], info="echo driver 5", memory="1G")
sh.impure("gpu/file", script=xin.ingest("run.sh"))
sh.impure("gpu/made", script=sh.build("script", script=t"echo true > run.sh"))
sh.build("table", script=t"cat {{hits}}/hits > t", export=True)
"#
        ),
    )
    .unwrap();
}

/// `xin …`: its exit code and output.
fn ran(dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let o = xin(dir, args);
    (o.status.code(), text(&o))
}

/// Field `k` of job `id` in `xin job impure --json`.
fn about(dir: &Path, id: &str, k: &str) -> Value {
    let o = xin(dir, &["job", "impure", "--json"]);
    assert!(o.status.success(), "{}", text(&o));
    let Value::Object(mut jobs) = Value::decode_lenient(&o.stdout).unwrap() else {
        panic!()
    };
    let Some(Value::Object(mut j)) = jobs.remove(id) else {
        panic!("{id}")
    };
    j.remove(k).unwrap()
}

fn grant(dir: &Path, id: &str) -> String {
    match about(dir, id, "grant") {
        Value::Str(s) => s,
        g => panic!("{g:?}"),
    }
}

/// It runs only where it is named, once; its result is used by later builds.
#[test]
fn runs_where_it_is_named() {
    if skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    impure_project(dir, "");
    let (code, out) = ran(dir, &["build"]);
    assert_eq!(code, Some(3), "{out}");
    assert!(
        out.contains(r#""xin run 'gpu/hits'" runs it here"#),
        "{out}"
    );
    for (args, why) in [
        (&["run", "table"][..], "table is not an impure job"),
        (&["build", "--run", "gpu/hist"], "did you mean: gpu/hits"),
    ] {
        let (code, out) = ran(dir, args);
        assert!(code == Some(1) && out.contains(why), "{out}");
    }
    let (code, out) = ran(dir, &["run", "-n", "gpu/hits"]);
    assert!(
        code == Some(2) && out.contains("run       gpu/hits"),
        "{out}"
    );

    let (code, out) = ran(dir, &["build", "--run", "gpu/h*"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("runs      gpu/hits  with: /dev/kmsg"), "{out}");
    assert!(out.contains("built     table"), "{out}");
    assert_eq!(about(dir, "gpu/hits", "state"), Value::str("has a result"));
    // Not again: its result is pinned.
    let (code, out) = ran(dir, &["run", "gpu/hits"]);
    assert!(
        code == Some(0) && out.contains("cached    gpu/hits") && !out.contains("runs "),
        "{out}"
    );
    // Forgotten, it runs again, and what used the old result is built again.
    assert!(xin(dir, &["lock", "update", "gpu/hits"]).status.success());
    assert_eq!(ran(dir, &["build"]).0, Some(3));
    let (code, out) = ran(dir, &["build", "--run", "gpu/hits"]);
    assert!(code == Some(0) && out.contains("built     table"), "{out}");
    let (_, out) = ran(dir, &["job", "impure", "-v", "gpu/hits"]);
    for want in [
        "state    has a result",
        "/dev/kms*: /dev/kmsg",
        "env      TEST_GPU (not set here)",
        "info     echo driver 5",
        "last run ok, ",
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }

    // Without what it needs it fails, and doesn't do without.
    let program = fs::read_to_string(dir.join("xinfile.py")).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        program.replace("/dev/kms*", "/dev/xin-none*"),
    )
    .unwrap();
    // The recipe is the same: still its result.
    assert_eq!(ran(dir, &["build"]).0, Some(0));
    assert!(xin(dir, &["lock", "update", "gpu/hits"]).status.success());
    let (code, out) = ran(dir, &["run", "gpu/hits"]);
    assert!(
        code == Some(1) && out.contains("host_paths /dev/xin-none*: nothing here matches"),
        "{out}"
    );
}

/// A grant is for what was looked at: the recipe, the holes and the script's file; not the tools.
#[test]
fn grants_are_for_what_was_seen() {
    if skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    impure_project(dir, "");
    assert!(xin(dir, &["eval"]).status.success());
    let (hits, file) = (grant(dir, "gpu/hits"), grant(dir, "gpu/file"));
    assert_ne!(hits, file);
    assert_eq!(about(dir, "gpu/made", "grant"), Value::Null);
    let Value::Str(why) = about(dir, "gpu/made", "no_grant") else {
        panic!()
    };
    assert!(why.contains("comes from script"), "{why}");

    // Tools are in it by name.
    fs::write(dir.join("base/more"), "x").unwrap();
    let with = |id: &str, g: &str| ran(dir, &["run", &format!("{id}@{g}")]);
    let (code, out) = with("gpu/file", &file);
    assert_eq!(code, Some(0), "{out}");

    fs::write(dir.join("run.sh"), "echo two > f\n").unwrap();
    let (code, out) = with("gpu/file", &file);
    assert!(
        code == Some(3) && out.contains(&format!("isn't what the grant {file} is for")),
        "{out}"
    );
    let (code, out) = with("gpu/file", &grant(dir, "gpu/file"));
    assert_eq!(code, Some(0), "{out}");

    // More holes, or another script.
    let program = fs::read_to_string(dir.join("xinfile.py")).unwrap();
    for (a, b) in [
        (
            r#"host_env=["TEST_GPU"]"#,
            r#"host_env=["TEST_GPU", "HOME_DIR"]"#,
        ),
        ("[ -c /dev/kmsg ]", "true; [ -c /dev/kmsg ]"),
    ] {
        fs::write(dir.join("xinfile.py"), program.replace(a, b)).unwrap();
        let (code, out) = with("gpu/hits", &hits);
        assert_eq!(code, Some(3), "{out}");
    }
    fs::write(dir.join("xinfile.py"), program).unwrap();
    let (code, out) = with("gpu/hits", &hits);
    assert_eq!(code, Some(0), "{out}");
}

/// A run beside another xin: that one waits for the result, and the job may change meanwhile.
#[test]
fn a_run_goes_on_beside_other_builds() {
    if skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    impure_project(dir, "sleep 6; ");
    let run = Command::new(XIN)
        .args(["--no-status", "run", "gpu/hits"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let running = dir.join(".xin/store/cache/running");
    while fs::read_dir(&running).map_or(0, |d| d.count()) == 0 {
        assert!(std::time::Instant::now() < end, "it didn't start");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let (code, out) = ran(dir, &["build", "--run", "gpu/hits"]);
    assert!(
        code == Some(3) && out.contains("it runs now (pid "),
        "{out}"
    );
    assert_eq!(about(dir, "gpu/hits", "state"), Value::str("running"));
    impure_project(dir, "");
    let (_, out) = ran(dir, &["build"]);
    assert!(
        out.contains("a run for what it was before goes on"),
        "{out}"
    );
    let o = run.wait_with_output().unwrap();
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("gpu/hits: the result is for what the job was when it started"),
        "{out}"
    );
    impure_project(dir, "sleep 6; ");
    let (code, out) = ran(dir, &["build"]);
    assert!(
        code == Some(0) && out.contains("cached    gpu/hits"),
        "{out}"
    );
}
