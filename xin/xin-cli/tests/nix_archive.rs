//! `xin store nix archive` (D-106) through the `xin` binary: copied imports, the archive
//! of what a `nix` node was made from, and GC and pruned clones keeping it.
//!
//! Needs the sandbox and a Nix daemon, and `XIN_BOOTSTRAP` inside `/nix/store` (the test
//! flake takes busybox from there, so it needs neither nixpkgs nor network).

mod common;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

use common::{project, text, xin};
use fs_err as fs;
use xin_sandbox::nix::{ExprInput, ExprSpec, NixSpec, ensure_available, resolve, resolve_expr};
use xin_store::{ImportMode, LockFile, NixPath, Store, Value};

/// A tool built from a download (a fixed-output derivation, which the tool doesn't
/// reference at run time), a plain source (`./note.txt`) and a non-flake input (`bb`).
const FLAKE: &str = r#"{
  inputs.bb = { url = "path:@BB@"; flake = false; };
  outputs = { self, bb }: let
    system = "x86_64-linux";
    sh = name: cmd: extra: derivation ({ inherit name system; builder = "${bb}/bin/busybox"; args = [ "sh" "-c" cmd ]; PATH = "${bb}/bin"; } // extra);
    download = sh "download.txt" "echo downloaded > $out" {
      outputHashMode = "flat"; outputHashAlgo = "sha256";
      outputHash = "sha256-MAMamDFnTdaEw4FzmazryIoRbOWno/vAzzTZJSGlNOY=";
    };
  in {
    packages.${system}.default = sh "tool" ''
      echo building the tool
      mkdir -p $out
      read d < ${download}
      echo "$d, $(cat ${./note.txt})" > $out/note
    '' {};
  };
}
"#;

fn nix_tests() -> Option<String> {
    let bb = std::env::var("XIN_BOOTSTRAP").unwrap_or_default();
    let nix = Command::new("nix")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some()
        || std::env::var_os("XIN_SKIP_NIX_TESTS").is_some()
        || !nix
        || !bb.starts_with("/nix/store/")
    {
        eprintln!("skipped: needs the sandbox, Nix and XIN_BOOTSTRAP in /nix/store");
        return None;
    }
    // The store path busybox is in.
    Some(bb.split('/').take(4).collect::<Vec<_>>().join("/"))
}

#[test]
fn archive_copies_what_a_nix_node_was_made_from() {
    let Some(bb) = nix_tests() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    let flake = dir.join("flake");
    fs::create_dir_all(&flake).unwrap();
    fs::write(flake.join("flake.nix"), FLAKE.replace("@BB@", &bb)).unwrap();
    fs::write(flake.join("note.txt"), "noted").unwrap();
    let st = Command::new("nix")
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "flake",
            "lock",
        ])
        .current_dir(&flake)
        .status()
        .unwrap();
    assert!(st.success());
    let graph = r#"{"xin": 1, "nodes": {
        "base": {"kind": "ingest", "drv": {"path": "base"}},
        "tool": {"kind": "nix", "drv": {"flake": "./flake"}},
        "use": {"kind": "build", "drv": {"base": "base", "inputs": {"t": "tool"}, "script": "cat $in_t/note > f"}}
    }}"#;
    fs::write(dir.join("xin.json"), graph).unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(dir.join("results/use/f")).unwrap(),
        "downloaded, noted\n"
    );

    // Before archiving, a pruned clone depends on this host's Nix store, and says so.
    let o = xin(dir, &["store", "pruned-clone", "rooted", "use"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        text(&o).contains("only rooted in this host's /nix/store"),
        "{}",
        text(&o)
    );

    let o = xin(dir, &["store", "nix", "archive", "-n"]);
    assert!(
        o.status.success() && text(&o).contains("would archive tool: /nix/store/"),
        "{}",
        text(&o)
    );
    let o = xin(dir, &["store", "nix", "archive"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(
        out.contains("archived tool: /nix/store/") && out.contains("-tool\n"),
        "{out}"
    );
    assert!(
        out.contains("2 derivation(s), 1 download(s); 2 flake source(s)"),
        "{out}"
    );
    assert!(out.contains("  copied ") && !out.contains(", 0 B"), "{out}");

    // By its job, too (D-196).
    let o = xin(dir, &["store", "forget", "-n", "tool"]);
    assert!(
        o.status.success() && text(&o).contains("would go tool"),
        "{}",
        text(&o)
    );

    let store = Store::open(&dir.join(".xin/store"), None).unwrap();
    let rec = store
        .nix_archive(&tool_path(&store, dir))
        .unwrap()
        .expect("an archive record");
    let names: Vec<&str> = rec.paths.iter().map(NixPath::name).collect();
    for want in [
        "tool.drv",
        "download.txt.drv",
        "download.txt",
        "note.txt",
        "source",
    ] {
        assert!(names.contains(&want), "{want}: {names:?}");
    }
    assert_eq!(
        rec.sources.keys().map(String::as_str).collect::<Vec<_>>(),
        ["", "bb"]
    );
    assert!(rec.drv.as_ref().is_some_and(|d| d.name() == "tool.drv"));
    // Nix's build log is kept with it, and `xin job log` shows it from there.
    let log = rec.log.expect("the build log archived");
    assert!(
        String::from_utf8_lossy(&store.read_log_bytes(&log).unwrap()).contains("building the tool")
    );
    let o = xin(dir, &["job", "log", "tool"]);
    assert!(
        o.status.success()
            && String::from_utf8_lossy(&o.stdout).contains("building the tool")
            && String::from_utf8_lossy(&o.stderr).contains("from this store's archive"),
        "{}",
        text(&o)
    );
    // Everything is copied, the tool included, and its root is gone: the copy is the authority.
    for p in rec.paths.iter().chain([&rec.path]) {
        let i = store
            .nix_import(p)
            .unwrap()
            .unwrap_or_else(|| panic!("{p}: not imported"));
        assert!(
            matches!(i.mode, ImportMode::Copied(oh) if store.available(&oh)),
            "{p}: {:?}",
            i.mode
        );
    }
    assert!(
        !store
            .root()
            .join("roots/nix")
            .join(rec.path.basename())
            .exists()
    );
    drop(store);

    // Again: nothing to do.
    let o = xin(dir, &["store", "nix", "archive"]);
    assert!(
        o.status.success()
            && text(&o).contains("1 path(s) already archived")
            && !text(&o).contains("archived tool"),
        "{}",
        text(&o)
    );

    // A build runs on the copy, and doesn't root the path again.
    fs::write(dir.join("xin.json"), graph.replace("> f", "> g")).unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(dir.join("results/use/g")).unwrap(),
        "downloaded, noted\n"
    );
    let store = Store::open(&dir.join(".xin/store"), None).unwrap();
    let tool = tool_path(&store, dir);
    assert!(
        !store
            .root()
            .join("roots/nix")
            .join(tool.basename())
            .exists()
    );
    drop(store);

    // GC keeps the archive with the live tool.
    let o = xin(dir, &["store", "gc"]);
    assert!(o.status.success(), "{}", text(&o));
    let store = Store::open(&dir.join(".xin/store"), None).unwrap();
    let rec = store.nix_archive(&tool).unwrap().unwrap();
    for p in &rec.paths {
        assert!(store.nix_available(p), "{p}: collected");
    }
    drop(store);

    // A pruned clone takes the archive along, and needs no Nix roots.
    let o = xin(dir, &["store", "pruned-clone", "copied", "use"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!text(&o).contains("only rooted"), "{}", text(&o));
    let clone = Store::open(&dir.join("copied"), None).unwrap();
    assert_eq!(clone.nix_archive(&tool).unwrap().as_ref(), Some(&rec));
    assert!(
        clone.read_log_bytes(&rec.log.unwrap()).is_some(),
        "the build log"
    );
    for p in rec.paths.iter().chain([&tool]) {
        assert!(clone.nix_available(p), "{p}: not in the clone");
    }
    assert!(
        !clone.root().join("roots/nix").exists()
            || fs::read_dir(clone.root().join("roots/nix"))
                .unwrap()
                .next()
                .is_none()
    );
}

/// D-192: `xin store nix verify` reads the copies; what is missing, archiving again brings
/// back, though its records say it was archived. Resolves the node without `xin build`, so it
/// needs Nix, but not the sandbox.
#[test]
fn verify_finds_what_an_archive_lost() {
    let Some(bb) = nix_tests() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let flake = dir.join("flake");
    fs::create_dir_all(&flake).unwrap();
    fs::write(flake.join("flake.nix"), FLAKE.replace("@BB@", &bb)).unwrap();
    fs::write(flake.join("note.txt"), "noted").unwrap();
    let st = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes"])
        .args(["flake", "lock"])
        .current_dir(&flake)
        .status()
        .unwrap();
    assert!(st.success());
    let store = Store::init(&dir.join(".xin/store"), Default::default()).unwrap();
    fs::write(dir.join("xin.json"), r#"{"xin": 1, "nodes": {}}"#).unwrap();
    let mut lock = LockFile::load(&dir.join("xin.lock")).unwrap();
    let mut spec = NixSpec::attr("./flake", None);
    spec.dir = Some(dir.to_owned());
    resolve(&store, &mut lock, &spec, Some("tool")).unwrap();
    lock.save().unwrap();
    let run = |ok: bool, args: &[&str]| {
        let o = xin(dir, args);
        assert_eq!(o.status.success(), ok, "{args:?}: {}", text(&o));
        text(&o)
    };
    let out = run(false, &["store", "nix", "verify"]);
    assert!(out.contains("-tool: not archived"), "{out}");
    run(true, &["store", "nix", "archive"]);
    let out = run(true, &["store", "nix", "verify", "tool"]);
    assert!(out.starts_with("ok      tool: /nix/store/"), "{out}");
    let out = run(false, &["store", "nix", "verify", "tool", "other"]);
    assert!(out.contains("other: uses no nix node"), "{out}");

    let rec = store.nix_archive(&tool_path(&store, dir)).unwrap().unwrap();
    let copy = |name: &str| {
        let p = rec.paths.iter().find(|p| p.name() == name).unwrap();
        store.nix_copy(p).unwrap()
    };
    let (note, download) = (copy("note.txt"), copy("download.txt"));
    fs::remove_file(store.manifest_path(&note)).unwrap();
    let out = run(false, &["store", "nix", "verify"]);
    assert!(
        out.contains("-note.txt: its copy oh_") && out.contains("copies what is missing"),
        "{out}"
    );
    run(true, &["store", "nix", "archive"]);
    run(true, &["store", "nix", "verify"]);

    let file = store.object_path(&download);
    fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&file, "DOWNLOADED\n").unwrap();
    let out = run(false, &["store", "nix", "verify"]);
    assert!(
        out.contains("-download.txt: damaged: its NAR hash is sha256-")
            && !out.contains("-note.txt"),
        "{out}"
    );
}

/// D-193: `--eval` evaluates every kind of node from its archive alone, and says what the
/// archive lacks. As above, without the sandbox's cgroups.
#[test]
fn verify_eval_needs_nothing_but_the_archive() {
    let Some(bb) = nix_tests() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let flake = dir.join("flake");
    fs::create_dir_all(flake.join("sub")).unwrap();
    // The tool knows when its flake was changed; `ifd` reads what a build made.
    let text = FLAKE
        .replace("@BB@", &bb)
        .replace(
            "packages.${system}.default =",
            r#"packages.${system} = {
      ifd = sh "ifd" "echo ${builtins.readFile (sh "gen" "echo hi > $out" {})} > $out" {};
      default ="#,
        )
        .replace("'' {};", "'' { changed = toString self.lastModified; }; };");
    assert!(text.contains("ifd =") && text.contains("changed ="));
    fs::write(flake.join("flake.nix"), &text).unwrap();
    fs::write(flake.join("note.txt"), "noted").unwrap();
    fs::write(flake.join("sub/flake.nix"), &text).unwrap();
    fs::write(flake.join("sub/note.txt"), "below").unwrap();
    // Another busybox, for overriding the flake's.
    let other = dir.join("other");
    fs::create_dir_all(other.join("bin")).unwrap();
    fs::write(other.join("flake.nix"), "{ outputs = _: { }; }").unwrap();
    fs::copy(format!("{bb}/bin/busybox"), other.join("bin/busybox")).unwrap();
    for a in ["sh", "cat", "mkdir", "echo"] {
        fs_err::os::unix::fs::symlink("busybox", other.join("bin").join(a)).unwrap();
    }
    for f in [&flake, &flake.join("sub")] {
        let st = Command::new("nix")
            .args(["--extra-experimental-features", "nix-command flakes"])
            .args(["flake", "lock"])
            .current_dir(f)
            .status()
            .unwrap();
        assert!(st.success());
    }
    let store = Store::init(&dir.join(".xin/store"), Default::default()).unwrap();
    fs::write(dir.join("xin.json"), r#"{"xin": 1, "nodes": {}}"#).unwrap();
    let mut lock = LockFile::load(&dir.join("xin.lock")).unwrap();
    let url = format!("path:{}", flake.display());
    let overrides = [("bb".to_owned(), format!("path:{}", other.display()))];
    let ways = [
        ("attr", NixSpec::attr(&url, None)),
        ("below", NixSpec::attr(&format!("{url}?dir=sub"), None)),
        ("expr", NixSpec::expr(&url, "p: p.default")),
        ("ifd", NixSpec::attr(&url, Some("ifd"))),
    ];
    let mut paths = BTreeMap::new();
    for (job, mut spec) in ways {
        let r = resolve(&store, &mut lock, &spec, Some(job)).unwrap();
        paths.insert(job.to_owned(), r.paths[0].clone());
        if job != "ifd" && job != "below" {
            spec.overrides = overrides.clone().into();
            let job = format!("{job}-overridden");
            let r = resolve(&store, &mut lock, &spec, Some(&job)).unwrap();
            paths.insert(job, r.paths[0].clone());
        }
    }
    assert_ne!(paths["attr"], paths["attr-overridden"]);
    let expr = |expr: &str| ExprSpec {
        expr: expr.to_owned(),
        inputs: [("t".to_owned(), ExprInput::Nix(paths["attr"].clone()))].into(),
    };
    let built = r#"{ t, system }: derivation { name = "e"; inherit system; builder = "/bin/sh"; args = [ "-c" "read x < ${t}/note; echo $x > $out" ]; }"#;
    let written = r#"{ t, system }: builtins.toFile "x" (builtins.readFile "${t}/note")"#;
    for (job, e) in [("built", built), ("written", written)] {
        resolve_expr(&store, &mut lock, &expr(e), Some(job)).unwrap();
    }
    lock.save().unwrap();

    let run = |ok: bool, args: &[&str]| {
        let o = xin(dir, args);
        assert_eq!(o.status.success(), ok, "{args:?}: {}", common::text(&o));
        common::text(&o)
    };
    run(true, &["store", "nix", "archive"]);
    // Nothing of the project may help.
    fs::rename(&flake, dir.join("gone")).unwrap();
    fs::rename(&other, dir.join("gone-too")).unwrap();
    run(true, &["store", "nix", "verify"]);
    let verify = ["store", "nix", "verify", "--eval"];
    let out = run(false, &verify);
    assert_eq!(out.matches("ok      ").count(), 7, "{out}");
    assert!(
        out.contains("FAULTY  ifd: ") && out.contains("(import from derivation)"),
        "{out}"
    );

    // A download that isn't in the record any more, a flake told the wrong time.
    let tool = &paths["attr"];
    let good = store.nix_archive(tool).unwrap().unwrap();
    let attr = ["store", "nix", "verify", "--eval", "attr"];
    let mut a = good.clone();
    a.paths.retain(|p| p.name() != "download.txt");
    store.put_nix_archive(&a).unwrap();
    let out = run(false, &attr);
    assert!(
        out.contains("-download.txt: a rebuild needs it, and it is not in the archive"),
        "{out}"
    );
    let mut a = good.clone();
    let info = a.source_info.get_mut("").unwrap();
    info.insert("lastModified".to_owned(), Value::Int(7));
    store.put_nix_archive(&a).unwrap();
    let out = run(false, &attr);
    assert!(
        out.contains("-tool.drv: the archived sources evaluate to /nix/store/"),
        "{out}"
    );

    // An archive made before what evaluating needs was kept: archiving again adds it.
    let mut a = good.clone();
    a.source_info.clear();
    store.put_nix_archive(&a).unwrap();
    let out = run(false, &attr);
    assert!(out.contains("copies what is missing"), "{out}");
    fs::rename(dir.join("gone"), &flake).unwrap();
    run(true, &["store", "nix", "archive", "attr"]);
    run(true, &attr);
    assert_eq!(store.nix_archive(tool).unwrap().unwrap(), good);
}

/// D-195: the tool builds from the archive alone, and what comes out otherwise is said.
#[test]
fn verify_rebuild_builds_from_the_archive() {
    let Some(bb) = nix_tests() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let flake = dir.join("flake");
    fs::create_dir_all(&flake).unwrap();
    // `chance` is never the same; `on-it` needs it at run time, and is.
    let text_ = FLAKE.replace("@BB@", &bb).replace(
        "packages.${system}.default =",
        r#"packages.${system} = {
      inherit download;
      nap = sh "nap" "sleep 5; echo > $out" {};
      on-it = sh "on-it" "echo ${chance} > $out" {};
      default ="#,
    );
    let text_ = text_.replace("'' {};", "'' {}; };").replace(
        "  in {",
        r#"    chance = sh "chance" "cat /proc/sys/kernel/random/uuid > $out" {};
  in {"#,
    );
    fs::write(flake.join("flake.nix"), &text_).unwrap();
    fs::write(flake.join("note.txt"), "noted").unwrap();
    let st = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes"])
        .args(["flake", "lock"])
        .current_dir(&flake)
        .status()
        .unwrap();
    assert!(st.success());
    let store = Store::init(&dir.join(".xin/store"), Default::default()).unwrap();
    fs::write(dir.join("xin.json"), r#"{"xin": 1, "nodes": {}}"#).unwrap();
    let mut lock = LockFile::load(&dir.join("xin.lock")).unwrap();
    let url = format!("path:{}", flake.display());
    for (job, attr) in [
        ("tool", None),
        ("on-it", Some("on-it")),
        ("download", Some("download")),
        ("nap", Some("nap")),
    ] {
        resolve(&store, &mut lock, &NixSpec::attr(&url, attr), Some(job)).unwrap();
    }
    lock.save().unwrap();
    let o = xin(dir, &["store", "nix", "archive"]);
    assert!(o.status.success(), "{}", text(&o));
    fs::remove_dir_all(&flake).unwrap();

    let temp = dir.join("temp");
    fs::create_dir(&temp).unwrap();
    let o = Command::new(common::XIN)
        .args(["store", "nix", "verify", "--rebuild"])
        .args(["tool", "on-it", "download"])
        .current_dir(dir)
        .env("TMPDIR", &temp)
        .output()
        .unwrap();
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    let line = |job: &str| {
        let start = format!("ok      {job}: ");
        out.lines().find(|l| l.starts_with(&start)).expect(&out)
    };
    assert!(line("tool").ends_with(", rebuilt: identical"), "{out}");
    assert!(line("on-it").ends_with(", rebuilt: not identical"), "{out}");
    assert!(
        out.contains("-chance: builds, but not to the same bytes"),
        "{out}"
    );
    assert!(line("download").ends_with(", nothing to build"), "{out}");
    // The download was taken from the archive; the tool, `chance` and `on-it` were built.
    assert_eq!(out.matches("building ").count(), 3, "{out}");
    assert!(!out.contains(": download.txt.drv"), "{out}");
    assert_eq!(fs::read_dir(&temp).unwrap().count(), 0, "left behind");

    // Stopped while it builds, it leaves nothing behind either.
    let mut child = Command::new(common::XIN)
        .args(["store", "nix", "verify", "--rebuild", "nap"])
        .current_dir(dir)
        .env("TMPDIR", &temp)
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let first = lines.next().unwrap().unwrap();
    assert_eq!(first, "building 1 of 1: nap.drv");
    // SAFETY: our child, not waited for yet.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let rest: Vec<String> = lines.map(|l| l.unwrap()).collect();
    assert!(!child.wait().unwrap().success());
    assert!(rest.iter().any(|l| l.contains("interrupted")), "{rest:?}");
    assert_eq!(fs::read_dir(&temp).unwrap().count(), 0, "left behind");
}

/// D-196: a damaged copy is replaced as `verify` says, by forgetting it and archiving again; and
/// what was forgotten is used from Nix's store again.
#[test]
fn a_forgotten_copy_comes_back() {
    if nix_tests().is_none() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let store = Store::init(&dir.join(".xin/store"), Default::default()).unwrap();
    fs::write(dir.join("xin.json"), r#"{"xin": 1, "nodes": {}}"#).unwrap();
    let mut lock = LockFile::load(&dir.join("xin.lock")).unwrap();
    // Both are named by what is in them, so only this test's: they are deleted below.
    let text_ = format!(
        r#"_: builtins.toFile "top" "${{builtins.toFile "below" "{}"}}""#,
        dir.display()
    );
    let expr = ExprSpec {
        expr: text_,
        inputs: BTreeMap::new(),
    };
    let top = resolve_expr(&store, &mut lock, &expr, Some("top")).unwrap();
    let top = top.paths[0].clone();
    lock.save().unwrap();
    let below = store.nix_import(&top).unwrap().unwrap().refs[0].clone();
    let closure = store.nix_closure([top.clone()]).unwrap();
    assert_eq!(closure, [below.clone(), top.clone()].into());
    let run = |ok: bool, args: &[&str]| {
        let o = xin(dir, args);
        assert_eq!(o.status.success(), ok, "{args:?}: {}", common::text(&o));
        common::text(&o)
    };
    let archive = ["store", "nix", "archive"];
    let verify = ["store", "nix", "verify"];

    let out = run(false, &["store", "forget", top.as_str()]);
    assert!(out.contains("only in Nix's store"), "{out}");
    let unknown = "/nix/store/00000000000000000000000000000000-x";
    let out = run(false, &["store", "forget", unknown]);
    assert!(out.contains("no job of this store uses it"), "{out}");
    run(true, &archive);

    let copy = |p: &NixPath| store.nix_copy(p);
    let file = store.object_path(&copy(&below).unwrap());
    fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&file, "BROKEN").unwrap();
    let out = run(false, &verify);
    // Where it is, to compare it with the original.
    let at = out.lines().find_map(|l| l.strip_prefix("    the copy: "));
    assert_eq!(fs::read_to_string(at.expect(&out)).unwrap(), "BROKEN");
    let forget = format!("  xin store forget {below}\n  xin store nix archive\n");
    assert!(out.contains(&forget) && !out.contains("--realise"), "{out}");
    let forget = ["store", "forget", below.as_str()];
    let out = run(true, &[&forget[..], &["-n"]].concat());
    assert!(out.contains("would go") && copy(&below).is_some(), "{out}");
    let out = run(true, &forget);
    assert!(out.contains("copies Nix paths again"), "{out}");
    run(true, &archive);
    run(true, &verify);

    // Without archiving again: a job's closure is completed from Nix's store.
    run(true, &forget);
    assert!(!store.nix_available(&below) && store.nix_available(&top));
    ensure_available(&store, &closure).unwrap();
    assert_eq!(
        store.nix_import(&below).unwrap().unwrap().mode,
        ImportMode::Rooted
    );
    assert!(store.has_nix_root(&below) && copy(&top).is_some());
    // And the tool itself, by resolving its node.
    run(true, &["store", "forget", top.as_str()]);
    assert!(!store.nix_available(&top));
    resolve_expr(&store, &mut lock, &expr, Some("top")).unwrap();
    assert!(store.nix_available(&top) && store.has_nix_root(&top));

    // Nix has collected both.
    run(true, &archive);
    fs::remove_file(store.nix_root_link(&below).unwrap()).unwrap();
    let o = Command::new("nix-store")
        .args(["--delete", top.as_str(), below.as_str()])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", text(&o));
    fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&file, "BROKEN").unwrap();
    let out = run(false, &verify);
    assert!(
        out.contains(&format!("nix-store --realise {below}\n")),
        "{out}"
    );
    run(true, &forget);
    let e = ensure_available(&store, &closure).unwrap_err().to_string();
    assert!(
        e.contains(below.as_str()) && e.contains("`xin store nix archive`"),
        "{e}"
    );
    run(true, &archive);
    run(true, &verify);
    ensure_available(&store, &closure).unwrap();
}

/// A project in `dir` with these archived attributes of the real nixpkgs, and `version`, which is
/// put together here.
fn nixpkgs_archived(dir: &std::path::Path, attrs: &[&str]) -> Store {
    let store = Store::init(&dir.join(".xin/store"), Default::default()).unwrap();
    fs::write(dir.join("xin.json"), r#"{"xin": 1, "nodes": {}}"#).unwrap();
    let mut lock = LockFile::load(&dir.join("xin.lock")).unwrap();
    let nixpkgs = "github:NixOS/nixpkgs/14d4af170a8e85bc9734b08c8776bbd734f5db70";
    let version = r#"p: p.writeText "version" p.lib.version"#;
    let specs = attrs.iter().map(|a| (*a, NixSpec::attr(nixpkgs, Some(a))));
    for (job, spec) in specs.chain([("version", NixSpec::expr(nixpkgs, version))]) {
        resolve(&store, &mut lock, &spec, Some(job)).unwrap();
    }
    lock.save().unwrap();
    let o = xin(dir, &["store", "nix", "archive"]);
    assert!(o.status.success(), "{}", text(&o));
    store
}

/// D-195, the real thing: from a few hundred bytes of machine code to a C compiler. (`hello` takes
/// building gcc.)
#[test]
#[ignore = "needs network, builds a C compiler from nothing (~10 min: `cargo test`, nextest stops it)"]
fn verify_rebuild_of_nixpkgs() {
    if nix_tests().is_none() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let tcc = "minimal-bootstrap.tinycc-mes.compiler";
    nixpkgs_archived(tmp.path(), &[tcc]);
    let o = xin(tmp.path(), &["store", "nix", "verify", "--rebuild", tcc]);
    let out = text(&o);
    println!("{out}");
    assert!(
        o.status.success() && out.contains(", rebuilt: identical"),
        "{out}"
    );
}

/// D-193, the real thing: nixpkgs has when it was made in its version, and its source is only
/// a `github:` reference in the lock.
#[test]
#[ignore = "needs network, copies nixpkgs three times (~1 min, 1.5 GB)"]
fn verify_eval_of_nixpkgs() {
    if nix_tests().is_none() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    nixpkgs_archived(tmp.path(), &["hello"]);
    let o = xin(tmp.path(), &["store", "nix", "verify", "--eval"]);
    assert!(o.status.success(), "{}", text(&o));
}

/// D-194, the real thing: signatures, which cover a path's reference to itself, and every way
/// nixpkgs names a path by its content.
#[test]
#[ignore = "needs network, copies nixpkgs three times (~1.5 min, 2.5 GB)"]
fn restore_nixpkgs() {
    if nix_tests().is_none() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let store = nixpkgs_archived(dir, &["hello"]);
    let to = dir.join("nix");
    let to = to.to_str().unwrap();
    let args = ["store", "nix", "restore", "--all", "--to", to, "hello"];
    let o = xin(dir, &args);
    assert!(o.status.success(), "{}", text(&o));
    println!("{}", text(&o));
    same_as_on_host(&store, "hello", dir, to);
    // Nobody signed this one.
    let o = xin(dir, &["store", "nix", "restore", "--to", to, "version"]);
    assert!(
        !o.status.success() && text(&o).contains("-version: built, and not signed"),
        "{}",
        text(&o)
    );
    xin_store::store::force_remove(std::path::Path::new(to)).unwrap();
}

/// Every path of the archive of the node `job` uses is in the Nix store `to` as in the host's.
fn same_as_on_host(store: &Store, job: &str, dir: &std::path::Path, to: &str) {
    let lock = LockFile::load(&dir.join("xin.lock")).unwrap();
    let nodes = xin_sandbox::nix::archive::pinned_nodes(&lock, dir, &[job.to_owned()]).unwrap();
    let a = store.nix_archive(&nodes[0].paths[0]).unwrap().unwrap();
    let paths: Vec<NixPath> = store.nix_archive_closure(&a).unwrap().into_iter().collect();
    let infos = |args: &[&str]| {
        let o = Command::new("nix")
            .args(["--extra-experimental-features", "nix-command"])
            .args(["path-info", "--json"])
            .args(args)
            .args(paths.iter().map(NixPath::as_str))
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", text(&o));
        let Value::Object(m) = Value::decode_lenient(&o.stdout).unwrap() else {
            panic!()
        };
        m
    };
    let (here, there) = (infos(&[]), infos(&["--store", to]));
    assert_eq!(here.len(), paths.len());
    for (p, i) in &here {
        for k in ["narHash", "narSize", "references", "ca"] {
            let (Value::Object(i), Value::Object(t)) = (i, &there[p]) else {
                panic!("{p}: {:?}", there[p])
            };
            // Old entries of cache.nixos.org don't say that a download is named by its content;
            // we do, and Nix has checked it.
            if k == "ca" && i.get(k) == Some(&Value::Null) && p.contains(".tar.") {
                continue;
            }
            assert_eq!(i.get(k), t.get(k), "{p}: {k}");
        }
    }
}

/// D-194: copies go back into a Nix store, which checks them; what nobody signed only if asked.
#[test]
fn restore_puts_an_archive_back_into_nix() {
    let Some(bb) = nix_tests() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let flake = dir.join("flake");
    fs::create_dir_all(&flake).unwrap();
    // The tool refers to itself.
    let text_ = FLAKE
        .replace("@BB@", &bb)
        .replace("mkdir -p $out\n", "mkdir -p $out; echo $out > $out/self\n");
    assert!(text_.contains("/self"));
    fs::write(flake.join("flake.nix"), text_).unwrap();
    fs::write(flake.join("note.txt"), "noted").unwrap();
    let st = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes"])
        .args(["flake", "lock"])
        .current_dir(&flake)
        .status()
        .unwrap();
    assert!(st.success());
    let store = Store::init(&dir.join(".xin/store"), Default::default()).unwrap();
    fs::write(dir.join("xin.json"), r#"{"xin": 1, "nodes": {}}"#).unwrap();
    let mut lock = LockFile::load(&dir.join("xin.lock")).unwrap();
    let spec = NixSpec::attr(&format!("path:{}", flake.display()), None);
    resolve(&store, &mut lock, &spec, Some("tool")).unwrap();
    // Only this test's: it is deleted below.
    let expr = ExprSpec {
        expr: format!(r#"_: builtins.toFile "written" "{}""#, dir.display()),
        inputs: BTreeMap::new(),
    };
    let r = resolve_expr(&store, &mut lock, &expr, Some("written")).unwrap();
    let written = &r.paths[0];
    lock.save().unwrap();
    let run = |ok: bool, args: &[&str]| {
        let o = xin(dir, &[&["store", "nix"], args].concat());
        assert_eq!(o.status.success(), ok, "{args:?}: {}", common::text(&o));
        common::text(&o)
    };
    run(true, &["archive"]);

    // Into an empty store. All but the tool is named by its content.
    let to = dir.join("nix");
    let to = to.to_str().unwrap();
    let out = run(false, &["restore", "-n", "--to", to, "tool"]);
    assert!(out.contains("would restore 0 Nix path(s)"), "{out}");
    let out = run(false, &["restore", "--all", "--to", to]);
    assert!(
        out.contains("-tool: built, and not signed by a key")
            && out.contains("--realise /nix/store/")
            && out.contains("ok          written: "),
        "{out}"
    );
    // What is there is enough to build the tool again, as it says, without network.
    let again = dir.join("again");
    let again = again.to_str().unwrap();
    run(false, &["restore", "--all", "--to", again, "tool"]);
    let a = store.nix_archive(&tool_path(&store, dir)).unwrap().unwrap();
    let o = Command::new("nix-store")
        .args(["--store", again, "--option", "substituters", ""])
        .args(["--realise", a.drv.as_ref().unwrap().as_str()])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", common::text(&o));
    let out = run(true, &["restore", "--all", "--to", again, "tool"]);
    assert!(out.contains("\nrestored 0 Nix path(s)"), "{out}");
    same_as_on_host(&store, "tool", dir, again);
    xin_store::store::force_remove(std::path::Path::new(again)).unwrap();

    let all = ["restore", "--all", "--no-check-sigs", "--to", to];
    let out = run(true, &all);
    assert!(out.contains("\nrestored 1 Nix path(s)"), "{out}");
    same_as_on_host(&store, "tool", dir, to);
    let out = run(true, &all);
    assert!(out.contains("\nrestored 0 Nix path(s)"), "{out}");
    xin_store::store::force_remove(std::path::Path::new(to)).unwrap();

    // Into this machine's, which had collected it, with a root.
    let root = store.root().join("roots/nix").join(written.basename());
    assert!(fs::symlink_metadata(&root).is_err(), "archived");
    let o = Command::new("nix-store")
        .args(["--delete", written.as_str()])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", common::text(&o));
    assert!(!written.as_path().exists());
    let out = run(true, &["restore", "written"]);
    assert!(out.contains("\nrestored 1 Nix path(s)"), "{out}");
    assert_eq!(
        fs::read_to_string(written.as_path()).unwrap(),
        dir.to_str().unwrap()
    );
    assert_eq!(fs::read_link(&root).unwrap(), written.as_path());

    // A damaged copy isn't given to Nix, whatever is asked, nor what refers to it.
    let note = a.paths.iter().find(|p| p.name() == "note.txt").unwrap();
    let file = store.object_path(&store.nix_copy(note).unwrap());
    fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&file, "NOTED").unwrap();
    let out = run(false, &all);
    assert!(out.contains("-note.txt: damaged"), "{out}");
    let drv = std::path::Path::new(to).join("nix/store");
    assert!(!drv.join(a.drv.unwrap().basename()).exists());
    xin_store::store::force_remove(std::path::Path::new(to)).unwrap();
}

/// The tool's pinned path, from the lock file.
fn tool_path(_store: &Store, dir: &std::path::Path) -> NixPath {
    let lock = fs::read_to_string(dir.join("xin.lock")).unwrap();
    let i = lock.find("-tool\"").expect("tool pinned");
    let start = lock[..i].rfind("\"/nix/store/").unwrap() + 1;
    NixPath::new(&lock[start..i + 5]).unwrap()
}

/// D-188: an input may be a path inside a Nix node's store path, among others in a dict, also
/// once the path is a copy in the store; and one that isn't there is said before the job runs.
#[test]
fn a_dict_with_paths_inside_a_nix_node() {
    let Some(bb) = nix_tests() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    let flake = dir.join("flake");
    fs::create_dir_all(&flake).unwrap();
    fs::write(flake.join("flake.nix"), FLAKE.replace("@BB@", &bb)).unwrap();
    fs::write(flake.join("note.txt"), "noted").unwrap();
    fs::write(dir.join("a.txt"), "A\n").unwrap();
    let st = Command::new("nix")
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "flake",
            "lock",
        ])
        .current_dir(&flake)
        .status()
        .unwrap();
    assert!(st.success());
    let program = |script: &str, path: &str| {
        format!(
            r#"import xin
sh = xin.with_base(xin.ingest("base"))
tool = xin.nix("tool", flake="./flake")
d = {{"note": tool / "{path}", "a": xin.ingest("a.txt"), "whole": tool}}
sh.build("use", script=t"{script}", export=True)
"#
        )
    };
    let cat = r#"set -- {d}; cat $1 $2 $3/note > f; echo {d:labels} $2 >> f"#;
    fs::write(dir.join("xinfile.py"), program(cat, "note")).unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let got = fs::read_to_string(dir.join("results/use/f")).unwrap();
    assert!(
        got.starts_with("A\ndownloaded, noted\ndownloaded, noted\na note whole /nix/store/")
            && got.ends_with("-tool/note\n"),
        "{got}"
    );
    let o = xin(dir, &["job", "show", "use", "--json"]);
    assert!(
        o.status.success() && text(&o).contains("-tool/note\""),
        "{}",
        text(&o)
    );

    let gone = "d[\"note\"]: tool has nothing at bin/nope (/nix/store/";
    fs::write(dir.join("xinfile.py"), program(cat, "bin/nope")).unwrap();
    let o = xin(dir, &["build"]);
    assert!(
        !o.status.success() && text(&o).contains(gone),
        "{}",
        text(&o)
    );

    // On the copy, not the host's path.
    let o = xin(dir, &["store", "nix", "archive"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = xin(dir, &["build"]);
    assert!(
        !o.status.success() && text(&o).contains(gone),
        "{}",
        text(&o)
    );
    fs::write(
        dir.join("xinfile.py"),
        program(&cat.replace("> f", "> g"), "note"),
    )
    .unwrap();
    let o = xin(dir, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(fs::read_to_string(dir.join("results/use/g")).unwrap(), got);

    // In a Nix expression.
    let p = dir.join("expr");
    fs::create_dir(&p).unwrap();
    fs::write(
        p.join("xin.json"),
        r#"{"xin": 1, "nodes": {
        "tool": {"kind": "nix", "drv": {"flake": "../flake"}},
        "e": {"kind": "nix", "drv": {
            "expr": "{ t, system }: builtins.toFile \"x\" (builtins.readFile t)",
            "inputs": {"t": "tool:out/note"}}}
    }, "exports": {"default": {"e": ["out"]}}}"#,
    )
    .unwrap();
    let o = xin(&p, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        fs::read_to_string(p.join("results/e")).unwrap(),
        "downloaded, noted\n"
    );
}

/// `xin snapshot list` counts an input that is another one than in the build before: a Nix
/// node's result is a store path, not an object.
#[test]
fn an_edited_flake_is_a_changed_input() {
    let Some(bb) = nix_tests() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let flake = dir.join("flake");
    fs::create_dir_all(&flake).unwrap();
    fs::write(flake.join("flake.nix"), FLAKE.replace("@BB@", &bb)).unwrap();
    fs::write(flake.join("note.txt"), "one").unwrap();
    let st = Command::new("nix")
        .args(["--extra-experimental-features", "nix-command flakes"])
        .args(["flake", "lock"])
        .current_dir(&flake)
        .status()
        .unwrap();
    assert!(st.success());
    fs::write(
        dir.join("xin.json"),
        r#"{"xin": 1, "nodes": {"tool": {"kind": "nix", "drv": {"flake": "./flake"}}}}"#,
    )
    .unwrap();
    for note in ["one", "one", "two"] {
        fs::write(flake.join("note.txt"), note).unwrap();
        let o = xin(dir, &["build"]);
        assert!(o.status.success(), "{}", text(&o));
    }
    let o = xin(dir, &["snapshot", "list"]);
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    let rows: Vec<Vec<&str>> = out.lines().map(|l| l.split('\t').collect()).collect();
    let at = rows[0].iter().position(|c| *c == "INPUTS").unwrap();
    let inputs: Vec<&str> = rows[1..].iter().map(|r| r[at]).collect();
    assert_eq!(inputs, ["1", "0", "1"], "{out}");
}
