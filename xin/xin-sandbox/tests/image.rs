//! A job's sandbox as a directory (D-211). Runs no sandbox, only needs `XIN_BOOTSTRAP` (a static
//! busybox; the dev shell sets it) and, for the comparison, `python3`.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use fs_err as fs;
use xin_sandbox::*;
use xin_store::{Ih, InitOptions, Oh, ScanSpec, Store};

fn store(dir: &Path) -> Option<(Store, Oh)> {
    let Some(busybox) = std::env::var_os("XIN_BOOTSTRAP") else {
        assert!(std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some());
        return None;
    };
    let store = Store::init(&dir.join("store"), InitOptions::default()).unwrap();
    let base = ingest_busybox(&store, &PathBuf::from(busybox), &["sh", "cat"]).unwrap();
    Some((store, base))
}

fn job(base: Oh, script: &str, inputs: &[(&str, Oh)]) -> BuildJob {
    let mut argv: Vec<Vec<u8>> = exec::SCRIPT_PREFIX.iter().map(|p| p.to_vec()).collect();
    argv.push(script.into());
    BuildJob {
        base: base.into(),
        argv,
        env: BTreeMap::from([("note".to_owned(), b"it's $HOME".to_vec())]),
        inputs: inputs
            .iter()
            .map(|(n, oh)| (n.to_string(), Input::one(*oh)))
            .collect(),
        path: vec![],
        outputs: vec!["out".into(), "two".into()],
        salt: String::new(),
        list_env: true,
        net: false,
        secrets: Default::default(),
        cpu: None,
    }
}

fn put(store: &Store, job: &BuildJob) -> Ih {
    store.put_recipe(&job.recipe()).unwrap()
}

/// An executable `rewind` in `bin/` that runs `script`; the `PATH` to find it.
fn fake_rewind(dir: &Path, script: &str) -> String {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let p = bin.join("rewind");
    fs::write(&p, format!("#!/bin/sh\n{script}")).unwrap();
    fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    format!("{}:{}", bin.display(), std::env::var("PATH").unwrap())
}

#[test]
fn an_image_has_what_the_job_sees() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((store, base)) = store(tmp.path()) else {
        return;
    };
    let st = store.stage().unwrap();
    fs::create_dir(st.payload()).unwrap();
    fs::write(st.payload().join("x"), "one\n").unwrap();
    fs_err::os::unix::fs::symlink("x", st.payload().join("link")).unwrap();
    let input = store.commit(&st, &ScanSpec::default()).unwrap().oh;
    let ih = put(&store, &job(base, "cat $in_r/link > f", &[("r", input)]));

    let dir = tmp.path().join("an image");
    image(&store, &ih, &dir, 3).unwrap();
    let root = dir.join("root");
    let xin = format!("xin-{}", &ih.digest.to_hex()[..16]);
    let at = root.join(&xin).join("o").join(input.digest.sharded_path());
    assert_eq!(fs::read_to_string(at.join("link")).unwrap(), "one\n");
    assert_eq!(fs::read_link(at.join("link")).unwrap(), Path::new("x"));
    assert_eq!(
        fs::read_link(root.join("bin/sh")).unwrap(),
        Path::new("/xin-base/bin/sh")
    );
    assert!(root.join("xin-base/bin/busybox").is_file());
    assert!(root.join("tmp").is_dir() && root.join("homeless").is_dir());
    for out in ["out", "two"] {
        let out = root.join(&xin).join("o/_out").join(out);
        assert_eq!(fs::read_dir(out).unwrap().count(), 0);
    }
    assert_eq!(
        fs::read_to_string(root.join("etc/xin/script")).unwrap(),
        "cat $in_r/link > f"
    );

    // What `rewind` is given, argument by argument, from any directory.
    let path = fake_rewind(tmp.path(), "echo \"$XIN_OUTPUTS\"; printf '%s\\n' \"$@\"");
    let o = Command::new(dir.join("rewind-check"))
        .args(["--dirents", "2"])
        .current_dir("/")
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
    let args = String::from_utf8(o.stdout).unwrap();
    let args: Vec<&str> = args.lines().collect();
    let has = |pair: [&str; 2]| assert!(args.windows(2).any(|w| w == pair), "{pair:?}: {args:?}");
    assert_eq!(args[0], format!("/{xin}/o/_out"));
    assert_eq!(args[1], "check");
    has(["--root", root.to_str().unwrap()]);
    has(["--cores", "3"]);
    has(["--cwd", &format!("/{xin}/o/_out/out")]);
    has(["--env", "note=it's $HOME"]);
    has(["--env", "OMP_NUM_THREADS=3"]);
    has(["--env", "PATH=/xin-base/bin"]);
    has(["--env", "out_two=../two"]);
    has(["--dirents", "2"]);
    let command = ["--", "/bin/sh", "-e", "-o", "pipefail", "/etc/xin/script"];
    assert!(args.ends_with(&command), "{args:?}");

    // The directory must be new, and what is in it stays.
    assert!(image(&store, &ih, &dir, 3).is_err());
    assert!(root.join("etc/xin/script").exists());
    // It can be deleted, though the store's objects are read-only.
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_job_with_network_has_no_image() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((store, base)) = store(tmp.path()) else {
        return;
    };
    let mut net = job(base, "true", &[]);
    net.net = true;
    net.outputs = vec!["out".into()];
    let ih = put(&store, &net);
    let dir = tmp.path().join("image");
    let e = image(&store, &ih, &dir, 1).unwrap_err();
    assert!(e.to_string().contains("needs the network"), "{e}");
    assert!(!dir.exists());
}

/// `same-outputs`, with the outputs of a run in a directory of its name.
#[test]
fn the_outputs_of_two_runs_are_compared() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((store, base)) = store(tmp.path()) else {
        return;
    };
    let ih = put(&store, &job(base, "true", &[]));
    let dir = tmp.path().join("image");
    image(&store, &ih, &dir, 1).unwrap();
    let runs = tmp.path().join("runs");
    let make = |run: &str, file: &str, mode: u32| {
        let out = runs.join(run).join("_out/out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("f"), file).unwrap();
        fs::set_permissions(out.join("f"), std::fs::Permissions::from_mode(mode)).unwrap();
        fs_err::os::unix::fs::symlink("f", out.join("link")).unwrap();
    };
    make("base", "a", 0o644);
    make("same", "a", 0o600);
    make("other", "b", 0o644);
    make("exec", "a", 0o755);
    make("more", "a", 0o644);
    fs::write(runs.join("more/_out/out/g"), "").unwrap();
    make("less", "b", 0o644);
    fs::remove_file(runs.join("less/_out/out/link")).unwrap();

    // `rewind cat <run> <step> <path> --archive tar`; each run ended at a step of its own.
    let script = format!(
        "[ \"$1 $4 $5 $6\" = 'cat /x/_out --archive tar' ] && [ \"$3\" = \"end-$2\" ] || exit 9\n\
         exec tar -C '{}'/\"$2\" -c _out\n",
        runs.display()
    );
    let path = fake_rewind(tmp.path(), &script);
    let judge = |run: &str| {
        let o = Command::new(dir.join("same-outputs"))
            .env("PATH", &path)
            .env("XIN_OUTPUTS", "/x/_out")
            .env("REWIND_RUN", run)
            .env("REWIND_BASE", "base")
            .env("REWIND_END", format!("end-{run}"))
            .output()
            .unwrap();
        (o.status.code(), String::from_utf8(o.stdout).unwrap())
    };
    let differs = |what: &str| (Some(1), format!("output {what}\n"));
    // Not before schedule 0's: neither the same nor different.
    assert_eq!(judge("same").0, Some(2));
    assert_eq!(judge("base"), (Some(0), String::new()));
    assert_eq!(judge("same"), (Some(0), String::new()));
    assert_eq!(judge("other"), differs("out/f differs"));
    assert_eq!(judge("exec"), differs("out/f differs"));
    assert_eq!(judge("more"), differs("out/g is new"));
    assert_eq!(judge("less"), differs("out/f differs (and 1 more)"));
    // `rewind` failed: no verdict.
    assert_eq!(judge("gone").0, Some(2));
}
