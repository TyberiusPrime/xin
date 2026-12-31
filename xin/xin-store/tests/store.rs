//! Store creation, opening, the commit protocol and realisation claims.

use std::collections::BTreeMap;
use std::fs::Permissions;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use fs_err as fs;
use fs_err::os::unix::fs::symlink;
use std::path::Path;

use xin_store::*;

/// An inline snapshot with what varies between runs (temp dirs, hashes, times, UUIDs) redacted.
macro_rules! snap {
    ($value:expr, @$expected:literal) => {
        insta::with_settings!({filters => vec![
            (r"[/\w.-]*/\.tmp\w+", "[tmp]"),
            (r"\b(oh|ih|snap|log)_[0-9a-f]{12,64}", "${1}_[hash]"),
            (r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d", "[time]"),
            (r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", "[uuid]"),
        ]}, {
            insta::assert_snapshot!($value, @$expected);
        })
    };
}

fn new_store(dir: &Path) -> Store {
    Store::init(&dir.join("store"), InitOptions::default()).unwrap()
}

/// Stage a small directory object with the given marker content.
fn stage_dir(store: &Store, marker: &str) -> Stage {
    let st = store.stage().unwrap();
    let p = st.payload();
    fs::create_dir_all(p.join("sub")).unwrap();
    fs::write(p.join("data.tsv"), marker).unwrap();
    fs::write(p.join("sub/run.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(p.join("sub/run.sh"), Permissions::from_mode(0o755)).unwrap();
    symlink("../data.tsv", p.join("sub/link")).unwrap();
    st
}

fn mode(p: &Path) -> u32 {
    fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
}

fn mtime(p: &Path) -> i64 {
    fs::symlink_metadata(p).unwrap().mtime()
}

fn tmp_is_empty(store: &Store) -> bool {
    // Only our own (empty) lease directory may remain.
    fs::read_dir(store.root().join("tmp"))
        .unwrap()
        .all(|e| fs::read_dir(e.unwrap().path()).unwrap().next().is_none())
}

#[test]
fn init_and_open() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let id = s.header().store_id.clone();
    assert!(s.writable());
    // A store in a repository ignores itself (D-160).
    assert_eq!(
        fs::read_to_string(s.root().join(".gitignore")).unwrap(),
        "# Written by xin: a store is never committed.\n*\n"
    );
    drop(s);

    let s = Store::open(&tmp.path().join("store"), Some(&id)).unwrap();
    assert_eq!(s.header().read, ReadPolicy::Group);
    assert!(!s.header().shared);

    assert!(matches!(
        Store::open(&tmp.path().join("store"), Some("other")).as_context(),
        Err(StoreError::WrongStore { .. })
    ));
    assert!(matches!(
        Store::open(tmp.path(), None).as_context(),
        Err(StoreError::NotAStore(_))
    ));
    assert!(matches!(
        Store::init(&tmp.path().join("store"), InitOptions::default()).as_context(),
        Err(StoreError::NotEmpty(_))
    ));
}

#[test]
fn unknown_header_version_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let h = s.root().join("xin-store.json");
    let text = fs::read_to_string(&h)
        .unwrap()
        .replace("\"xin_store\": 2", "\"xin_store\": 3");
    fs::set_permissions(&h, Permissions::from_mode(0o640)).unwrap();
    fs::write(&h, text).unwrap();
    assert!(matches!(
        Store::open(s.root(), None).as_context(),
        Err(StoreError::BadHeader { .. })
    ));
    assert!(matches!(
        store::upgrade(s.root()).as_context(),
        Err(StoreError::BadHeader { .. })
    ));
}

/// `s` as a format 1 store had it: each manifest with its tree inside, no tree files.
fn as_format_1(s: &Store) {
    for shard in fs::read_dir(s.root().join("m")).unwrap() {
        for e in fs::read_dir(shard.unwrap().path()).unwrap() {
            let p = e.unwrap().path();
            if p.extension().unwrap() != "json" {
                continue;
            }
            let Value::Object(mut m) = Value::decode_lenient(&fs::read(&p).unwrap()).unwrap()
            else {
                panic!()
            };
            let Value::Object(t) =
                Value::decode_lenient(&fs::read(p.with_extension("tree")).unwrap()).unwrap()
            else {
                panic!()
            };
            m.insert("tree".into(), t["tree"].clone());
            fs::remove_file(p.with_extension("tree")).unwrap();
            fs::remove_file(&p).unwrap();
            fs::write(&p, Value::Object(m).pretty()).unwrap();
        }
    }
    let h = s.root().join("xin-store.json");
    let text = fs::read_to_string(&h)
        .unwrap()
        .replace("\"xin_store\": 2", "\"xin_store\": 1");
    fs::set_permissions(&h, Permissions::from_mode(0o640)).unwrap();
    fs::write(&h, text).unwrap();
}

#[test]
fn an_old_store_is_refused_until_upgraded() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let a = s.commit(&stage_dir(&s, "a"), &ScanSpec::default()).unwrap();
    let b = s.commit(&stage_dir(&s, "b"), &ScanSpec::default()).unwrap();
    let root = s.root().to_owned();
    let want = (s.manifest(&a.oh).unwrap(), s.tree_value(&a.oh).unwrap());
    drop(s);
    as_format_1(&Store::open(&root, None).unwrap());

    match Store::open(&root, None).as_context() {
        Err(e @ StoreError::OldFormat(_)) => {
            snap!(e.to_string(), @"[tmp]/store: the store has an older format (its manifests hold their file tree); convert it with `xin store upgrade`")
        }
        other => panic!("{:?}", other.map(|_| ())),
    }
    // In use: refused.
    let lease = root.join("roots/tmp/someone");
    fs::write(&lease, "{}").unwrap();
    assert!(matches!(
        store::upgrade(&root).as_context(),
        Err(StoreError::UpgradeInUse(1))
    ));
    fs::remove_file(&lease).unwrap();

    // Interrupted after one manifest: the run after it does the rest.
    let bm = root
        .join("m")
        .join(format!("{}.json", b.oh.digest.sharded_path()));
    let Value::Object(mut full) = Value::decode_lenient(&fs::read(&bm).unwrap()).unwrap() else {
        panic!()
    };
    let (manifest, tree) = store::split_manifest(&Value::Object(full.clone())).unwrap();
    fs::write(bm.with_extension("tree"), tree.encode()).unwrap();
    fs::remove_file(&bm).unwrap();
    fs::write(&bm, manifest.pretty()).unwrap();
    full.remove("tree");

    let u = store::upgrade(&root).unwrap();
    assert_eq!((u.from, u.manifests), (1, 1));
    let s = Store::open(&root, None).unwrap();
    assert_eq!(
        (s.manifest(&a.oh).unwrap(), s.tree_value(&a.oh).unwrap()),
        want
    );
    assert_eq!(s.manifest(&b.oh).unwrap(), full);
    assert_eq!(s.tree(&b.oh).unwrap().oh(), b.oh);
    assert_eq!(s.tree(&a.oh).unwrap().oh(), a.oh);
    assert_eq!(
        store::upgrade(&root).unwrap(),
        store::Upgraded {
            from: 2,
            manifests: 0
        }
    );
}

#[test]
fn commit_directory_object() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let c = s.commit(&stage_dir(&s, "a"), &ScanSpec::default()).unwrap();
    assert!(!c.already_present);
    assert!(s.has_object(&c.oh));

    let o = s.object_path(&c.oh);
    // The committed tree hashes to its name.
    assert_eq!(hash_path(&o).unwrap().oh(), c.oh);
    // D-26 normalization: read-only everywhere, group-readable, mtime 1980.
    assert_eq!(mode(&o), 0o550);
    assert_eq!(mode(&o.join("sub")), 0o550);
    assert_eq!(mode(&o.join("data.tsv")), 0o440);
    assert_eq!(mode(&o.join("sub/run.sh")), 0o550);
    for p in [&o, &o.join("sub"), &o.join("data.tsv"), &o.join("sub/link")] {
        assert_eq!(mtime(p), NORMALIZED_MTIME, "{}", p.display());
    }
    // Manifest: deterministic (pretty-printed, D-40), names the object; its tree is a file
    // of its own, compact (D-94); together they are the whole manifest remotes send.
    let m = fs::read(s.manifest_path(&c.oh)).unwrap();
    let v = Value::decode_lenient(&m).unwrap();
    let Value::Object(map) = &v else { panic!() };
    assert_eq!(map["oh"], Value::str(c.oh.to_string()));
    assert!(!map.contains_key("tree"));
    let full = store::manifest_value(&c.node, &c.refs, &c.nix_refs);
    let (manifest, tree) = store::split_manifest(&full).unwrap();
    assert_eq!(m, manifest.pretty());
    assert_eq!(fs::read(s.tree_path(&c.oh)).unwrap(), tree.encode());
    assert_eq!(Value::Object(s.wire_manifest(&c.oh).unwrap()), full);
    assert_eq!(s.tree(&c.oh).unwrap(), c.node);
    assert!(tmp_is_empty(&s));
}

#[test]
fn commit_file_and_empty_dir_objects() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());

    let st = s.stage().unwrap();
    fs::write(st.payload(), "single file").unwrap();
    let c = s.commit(&{ st }, &ScanSpec::default()).unwrap();
    assert_eq!(c.oh, Node::file(false, b"single file").oh());
    assert!(s.object_path(&c.oh).is_file());

    let st = s.stage().unwrap();
    fs::write(st.payload(), "single file").unwrap();
    assert!(
        s.commit(&{ st }, &ScanSpec::default())
            .unwrap()
            .already_present
    );

    let st = s.stage().unwrap();
    fs::create_dir(st.payload()).unwrap();
    let c = s.commit(&{ st }, &ScanSpec::default()).unwrap();
    assert!(s.object_path(&c.oh).is_dir());
    assert!(tmp_is_empty(&s));
}

#[test]
fn identical_commit_is_discarded() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let a = s
        .commit(&stage_dir(&s, "same"), &ScanSpec::default())
        .unwrap();
    let b = s
        .commit(&stage_dir(&s, "same"), &ScanSpec::default())
        .unwrap();
    assert_eq!(a.oh, b.oh);
    assert!(b.already_present);
    assert!(tmp_is_empty(&s));
}

#[test]
fn concurrent_identical_commits() {
    let tmp = tempfile::tempdir().unwrap();
    let root = new_store(tmp.path()).root().to_owned();
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let root = root.clone();
            std::thread::spawn(move || {
                let s = Store::open(&root, None).unwrap();
                let c = s
                    .commit(&stage_dir(&s, "race"), &ScanSpec::default())
                    .unwrap();
                (c.oh, c.already_present)
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(results.iter().all(|(oh, _)| *oh == results[0].0));
    assert_eq!(results.iter().filter(|(_, present)| !present).count(), 1);
    let s = Store::open(&root, None).unwrap();
    assert!(s.has_object(&results[0].0));
}

#[test]
fn crash_between_place_and_manifest_is_repaired() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let c = s
        .commit(&stage_dir(&s, "crash"), &ScanSpec::default())
        .unwrap();
    let mpath = s.manifest_path(&c.oh);
    let original = fs::read(&mpath).unwrap();
    fs::remove_file(&mpath).unwrap(); // simulate: object placed, manifest never written
    assert!(!s.has_object(&c.oh));

    let again = s
        .commit(&stage_dir(&s, "crash"), &ScanSpec::default())
        .unwrap();
    assert!(again.already_present);
    assert_eq!(fs::read(&mpath).unwrap(), original);
}

/// An object deleted by hand (its manifest left behind) is absent; committing it again puts
/// it back.
#[test]
fn object_deleted_by_hand_is_absent_and_recommitted() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let c = s
        .commit(&stage_dir(&s, "gone"), &ScanSpec::default())
        .unwrap();
    let o = s.object_path(&c.oh);
    std::process::Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(&o)
        .status()
        .unwrap();
    fs::remove_dir_all(&o).unwrap();
    assert!(s.manifest_path(&c.oh).exists());
    assert!(!s.has_object(&c.oh) && !s.available(&c.oh));

    s.commit(&stage_dir(&s, "gone"), &ScanSpec::default())
        .unwrap();
    assert!(s.has_object(&c.oh));
    assert_eq!(fs::read_to_string(o.join("data.tsv")).unwrap(), "gone");
}

/// `forget` removes objects, unless an object that stays references them; within the set,
/// dependents go with what they reference.
#[test]
fn forget_refuses_referenced_objects() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let dep = s
        .commit(&stage_dir(&s, "dep"), &ScanSpec::default())
        .unwrap()
        .oh;
    let st = s.stage().unwrap();
    fs::write(
        st.payload(),
        format!("see ../../{}", dep.digest.sharded_path()),
    )
    .unwrap();
    let user = s
        .commit(
            &{ st },
            &ScanSpec {
                candidates: [dep.digest].into(),
                ..Default::default()
            },
        )
        .unwrap()
        .oh;
    let set = |ids: &[Oh]| {
        ids.iter()
            .copied()
            .collect::<std::collections::BTreeSet<Oh>>()
    };

    assert_eq!(
        s.forget(&set(&[dep]), false, false).unwrap()[&dep],
        vec![user]
    );
    assert!(s.has_object(&dep));
    // A dry run removes nothing.
    let plan = s.forget(&set(&[dep, user]), true, false).unwrap();
    assert!(plan.values().all(Vec::is_empty) && s.has_object(&dep) && s.has_object(&user));
    // Both at once: the user goes, so its dependency can.
    let done = s.forget(&set(&[dep, user]), false, false).unwrap();
    assert!(done.values().all(Vec::is_empty), "{done:?}");
    assert!(!s.has_object(&user) && !s.object_path(&user).exists() && !s.has_object(&dep));
    // Their manifests stay (D-146): what they referred to is still known.
    assert!(s.manifest_path(&user).exists() && s.manifest_path(&dep).exists());
    assert_eq!(s.refs(&user).unwrap(), vec![dep]);
    // --include-manifests: also of objects gone already.
    s.forget(&set(&[dep, user]), false, true).unwrap();
    assert!(!s.manifest_path(&user).exists() && !s.manifest_path(&dep).exists());
}

#[test]
fn references_and_closure_invariant() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let dep = s
        .commit(&stage_dir(&s, "dep"), &ScanSpec::default())
        .unwrap()
        .oh;
    let missing = Node::file(false, b"never committed").oh();
    let spec = ScanSpec {
        candidates: [dep.digest, missing.digest].into(),
        ..Default::default()
    };

    // A reference in a symlink target and one in file content, across a chunk border.
    let st = s.stage().unwrap();
    let p = st.payload();
    fs::create_dir(&p).unwrap();
    let rel = format!("../../{}/data.tsv", dep.digest.sharded_path());
    symlink(&rel, p.join("dep-link")).unwrap();
    let mut big = vec![b'.'; (1 << 20) - 20];
    big.extend_from_slice(rel.as_bytes());
    fs::write(p.join("big"), &big).unwrap();
    let c = s.commit(&{ st }, &spec).unwrap();
    assert_eq!(c.refs, [dep.digest].into());
    let Value::Object(m) =
        Value::decode_lenient(&fs::read(s.manifest_path(&c.oh)).unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(m["refs"], Value::Array(vec![Value::str(dep.to_string())]));

    // Referencing something not in the store violates D-10.
    let st = s.stage().unwrap();
    fs::write(st.payload(), format!("see {}", missing.digest.to_hex())).unwrap();
    assert!(
        matches!(s.commit(&{ st }, &spec).as_context(), Err(StoreError::MissingRef(id)) if *id == missing)
    );
    assert!(tmp_is_empty(&s));
}

#[test]
fn captured_absolute_path_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let spec = ScanSpec {
        forbidden: vec![Forbidden::new("sandbox root", b"/xin-1a2b3c".to_vec())],
        ..Default::default()
    };
    let st = s.stage().unwrap();
    fs::create_dir(st.payload()).unwrap();
    fs::write(
        st.payload().join("log.txt"),
        "reading /xin-1a2b3c/o/ab/cd/x",
    )
    .unwrap();
    match s.commit(&{ st }, &spec).as_context() {
        Err(StoreError::Capture { captures, total }) => {
            assert_eq!(*total, 1);
            assert_eq!(captures[0].path, Path::new("log.txt"));
            assert_eq!(captures[0].offset, 8);
        }
        other => panic!("{other:?}"),
    }
    assert!(tmp_is_empty(&s));
}

#[test]
fn special_files_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let st = s.stage().unwrap();
    fs::create_dir(st.payload()).unwrap();
    let _l = std::os::unix::net::UnixListener::bind(st.payload().join("sock")).unwrap();
    assert!(s.commit(&{ st }, &ScanSpec::default()).is_err());
    assert!(tmp_is_empty(&s));
}

#[test]
fn claims() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let a = s
        .commit(&stage_dir(&s, "a"), &ScanSpec::default())
        .unwrap()
        .oh;
    let b = s
        .commit(&stage_dir(&s, "b"), &ScanSpec::default())
        .unwrap()
        .oh;
    let ih = Value::object([("v", Value::Int(1))])
        .encode_with_id::<Ih>()
        .1;
    let outs = |oh: Oh| BTreeMap::from([("out".to_owned(), oh)]);

    assert_eq!(s.lookup(&ih).unwrap(), None);
    assert_eq!(s.claim(&ih, &outs(a), None).unwrap(), ClaimOutcome::New);
    assert_eq!(s.claim(&ih, &outs(a), None).unwrap(), ClaimOutcome::Same);
    assert_eq!(
        s.lookup(&ih).unwrap(),
        Some(Realisation {
            outputs: outs(a),
            conflicted: false
        })
    );

    // A different result: first wins, conflict marked, alternate kept.
    assert_eq!(
        s.claim(&ih, &outs(b), None).unwrap(),
        ClaimOutcome::Conflict { canonical: outs(a) }
    );
    let r = s.lookup(&ih).unwrap().unwrap();
    assert_eq!(r.outputs, outs(a));
    assert!(r.conflicted);
    let alt_dir = s
        .root()
        .join("r")
        .join(format!("{}.alt", ih.digest.sharded_path()));
    assert_eq!(fs::read_dir(alt_dir).unwrap().count(), 1);

    // Outputs must be committed first (ordering invariant, D-28).
    let ghost = Node::file(false, b"ghost").oh();
    let ih2 = Value::object([("v", Value::Int(2))])
        .encode_with_id::<Ih>()
        .1;
    assert!(matches!(
        s.claim(&ih2, &outs(ghost), None).as_context(),
        Err(StoreError::OutputNotCommitted(_))
    ));
}

#[test]
fn trash_and_owner_sweep() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let c = s
        .commit(&stage_dir(&s, "doomed"), &ScanSpec::default())
        .unwrap();
    assert!(s.trash(&c.oh).unwrap());
    assert!(!s.has_object(&c.oh));
    assert!(!s.object_path(&c.oh).exists());
    // The manifest stays (D-146); `trash_with_manifest` removes it.
    assert!(s.manifest_path(&c.oh).exists() && s.tree_path(&c.oh).exists());
    assert!(!s.trash_with_manifest(&c.oh).unwrap(), "no object any more");
    assert!(!s.manifest_path(&c.oh).exists() && !s.tree_path(&c.oh).exists());
    let shard = s.object_path(&c.oh).parent().unwrap().to_owned();
    assert_eq!(
        fs::read_dir(&shard).unwrap().count(),
        1,
        "trash entry present"
    );
    drop(s);

    // Opening sweeps trash we own.
    let s = Store::open(&tmp.path().join("store"), None).unwrap();
    assert_eq!(fs::read_dir(&shard).unwrap().count(), 0);

    // `xin store sweep` removes all trash (whoever owns it, given the rights) and says how much.
    let c = s
        .commit(&stage_dir(&s, "doomed too"), &ScanSpec::default())
        .unwrap();
    assert!(s.trash(&c.oh).unwrap());
    let shard = s.object_path(&c.oh).parent().unwrap().to_owned();
    let dry = s.sweep_all_trash(true);
    assert_eq!((dry.removed, dry.left.len()), (1, 0));
    // `doomed too`, the script and the link's target.
    assert_eq!(dry.bytes, 10 + 10 + 11);
    assert_eq!(
        fs::read_dir(&shard).unwrap().count(),
        1,
        "a dry run removes nothing"
    );
    let r = s.sweep_all_trash(false);
    assert_eq!((r.removed, r.left.len()), (1, 0));
    assert_eq!(r.bytes, dry.bytes);
    assert_eq!(fs::read_dir(&shard).unwrap().count(), 0);
    assert_eq!(s.sweep_all_trash(false).removed, 0);
}

#[test]
fn dead_leases_of_this_host_are_recovered() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let root = s.root().to_owned();
    drop(s);
    let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    let dead = Value::object([
        ("host", Value::str(host.trim())),
        ("boot_id", Value::str(boot.trim())),
        ("pid", Value::Int(i64::from(i32::MAX))),
        ("since", Value::Int(0)),
    ]);
    fs::write(root.join("roots/tmp/deadlease"), dead.encode()).unwrap();
    fs::create_dir_all(root.join("tmp/deadlease/stage/obj")).unwrap();
    fs::set_permissions(
        root.join("tmp/deadlease/stage/obj"),
        Permissions::from_mode(0o500),
    )
    .unwrap();
    let other_host = Value::object([("host", Value::str("elsewhere")), ("pid", Value::Int(1))]);
    fs::write(root.join("roots/tmp/otherlease"), other_host.encode()).unwrap();

    let _s = Store::open(&root, None).unwrap();
    assert!(!root.join("roots/tmp/deadlease").exists());
    assert!(!root.join("tmp/deadlease").exists());
    assert!(
        root.join("roots/tmp/otherlease").exists(),
        "other hosts are only reported"
    );
}

#[test]
fn destroy_store() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let c = s
        .commit(&{ stage_dir(&s, "x") }, &ScanSpec::default())
        .unwrap();
    assert!(s.has_object(&c.oh));
    assert_eq!(s.object_count(), 1);
    let root = s.root().to_owned();

    // Another live handle (same process here, but its own lease) blocks removal.
    let other = Store::open(&root, None).unwrap();
    let s = match s.destroy(false).as_context() {
        Err(StoreError::InUse(1)) => Store::open(&root, None).unwrap(),
        other => panic!("{other:?}"),
    };
    drop(other);
    s.destroy(false).unwrap();
    assert!(!root.exists(), "read-only objects are removed too");
}

#[test]
fn nix_refs_need_imports_and_are_recorded() {
    use xin_store::{ImportMode, NixImport, NixPath};
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let p = |b: &str| NixPath::new(&format!("/nix/store/{b}")).unwrap();
    let (tool, lib) = (
        p("rcykw2a14017igsv3jnkvd66dyb8krn6-tool"),
        p("shlmbv0gl2pdannqp2ngdpjh3i69isma-lib"),
    );
    let spec = ScanSpec {
        nix: [
            (tool.hash_part(), tool.clone()),
            (lib.hash_part(), lib.clone()),
        ]
        .into(),
        ..Default::default()
    };
    let script = format!("#!/bin/sh\nexec {tool}/bin/tool\n");
    let job_output = || {
        let st = s.stage().unwrap();
        fs::create_dir(st.payload()).unwrap();
        fs::write(st.payload().join("run.sh"), &script).unwrap();
        st
    };

    // Not imported: the closure check fails.
    match s.commit(&job_output(), &spec).as_context() {
        Err(StoreError::NixNotImported(x)) => assert_eq!(*x, tool),
        other => panic!("{other:?}"),
    }

    // Import both as copies (rooted would need the host's /nix/store).
    let record = |path: &NixPath, refs: Vec<NixPath>| {
        let copy = s
            .commit(&{ stage_dir(&s, path.basename()) }, &ScanSpec::default())
            .unwrap()
            .oh;
        NixImport {
            path: path.clone(),
            nar_hash: "sha256-x".into(),
            nar_size: 1,
            refs,
            sigs: vec![],
            mode: ImportMode::Copied(copy),
        }
    };
    s.put_nix_import(&record(&lib, vec![])).unwrap();
    s.put_nix_import(&record(&tool, vec![lib.clone()])).unwrap();
    assert!(s.nix_available(&tool));
    assert_eq!(
        s.nix_closure([tool.clone()]).unwrap(),
        [tool.clone(), lib.clone()].into()
    );

    let c = s.commit(&job_output(), &spec).unwrap();
    assert_eq!(
        c.nix_refs,
        [tool.clone()].into(),
        "only what the content mentions"
    );
    assert_eq!(s.nix_refs(&c.oh).unwrap(), vec![tool]);
}

#[test]
fn ingest_copies_and_caches() {
    use xin_store::Ingested;
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let data = tmp.path().join("data");
    fs::create_dir_all(data.join("sub")).unwrap();
    fs::write(data.join("a.tsv"), "1\t2\n").unwrap();
    fs::write(data.join("sub/run.sh"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(data.join("sub/run.sh"), Permissions::from_mode(0o755)).unwrap();
    symlink("../a.tsv", data.join("sub/link")).unwrap();

    let (oh, how) = s.ingest(&data).unwrap();
    assert_eq!(how, Ingested::Copied);
    assert_eq!(
        oh,
        xin_store::hash_path(&data).unwrap().oh(),
        "same hash as the original tree"
    );
    let obj = s.object_path(&oh);
    assert_eq!(
        fs::read_link(obj.join("sub/link")).unwrap(),
        Path::new("../a.tsv")
    );
    assert!(
        fs::metadata(obj.join("sub/run.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o100
            != 0
    );
    // Not a hardlink of the user's file.
    assert_ne!(
        fs::metadata(obj.join("a.tsv")).unwrap().ino(),
        fs::metadata(data.join("a.tsv")).unwrap().ino()
    );

    assert_eq!(s.ingest(&data).unwrap(), (oh, Ingested::Cached));
    fs::write(data.join("a.tsv"), "1\t3\n").unwrap();
    let (oh2, how2) = s.ingest(&data).unwrap();
    assert_eq!(how2, Ingested::Copied);
    assert_ne!(oh2, oh);

    // A single file.
    let (f, _) = s.ingest(&data.join("a.tsv")).unwrap();
    assert_eq!(fs::read_to_string(s.object_path(&f)).unwrap(), "1\t3\n");
}

/// D-181: a file ingested under a name is a directory holding it under that name, its stat
/// cached as for any ingest; GC sees it still at its source.
#[test]
fn a_file_ingested_under_a_name() {
    use xin_store::Ingested;
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let file = tmp.path().join("tool.py");
    fs::write(&file, "print(1)\n").unwrap();
    // A link to it is ingested under the name given, not the target's.
    symlink("tool.py", tmp.path().join("t.py")).unwrap();
    let name = Some("t.py");

    let (oh, how) = s.ingest_named(&tmp.path().join("t.py"), name, &[]).unwrap();
    assert_eq!(how, Ingested::Copied);
    let obj = s.object_path(&oh);
    assert_eq!(fs::read_to_string(obj.join("t.py")).unwrap(), "print(1)\n");
    assert_eq!(fs::read_dir(&obj).unwrap().count(), 1);
    assert_eq!(s.ingest_hash(&file, name).unwrap(), (oh, true));
    assert_eq!(
        s.ingest_named(&file, name, &[]).unwrap(),
        (oh, Ingested::Cached)
    );
    // Not the bare file's object.
    let (bare, _) = s.ingest(&file).unwrap();
    assert_ne!(bare, oh);
    assert_eq!(
        s.ingest_named(&file, name, &[]).unwrap().0,
        oh,
        "the same object after the bare ingest rewrote the stat cache"
    );

    fs::write(&file, "print(2)\n").unwrap();
    let (oh2, how2) = s.ingest_named(&file, name, &[]).unwrap();
    assert_eq!(how2, Ingested::Copied);
    assert_ne!(oh2, oh);
    assert_eq!(
        fs::read_to_string(s.object_path(&oh2).join("t.py")).unwrap(),
        "print(2)\n"
    );

    let dir = tmp.path().join("d");
    fs::create_dir(&dir).unwrap();
    let e = s.ingest_named(&dir, Some("d"), &[]).unwrap_err();
    assert!(e.to_string().contains("only a file"), "{e:?}");

    // Unused, and still at its source: GC deletes it (the source has it).
    let r = s.gc(&GcOptions::default()).unwrap();
    assert!(r.deleted.iter().any(|(o, _)| *o == oh2), "{r:?}");
}

/// D-181: a referenced file is a directory holding it under its name, nothing copied: the
/// stub leads to a link to the data. The pin is the data's alone, so one made before (or under
/// another name) holds.
/// A chain all of which is to go goes: what is referred to only from within isn't kept.
#[test]
fn forget_removes_a_whole_chain() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let mut chain = vec![
        s.commit(&stage_dir(&s, "first"), &ScanSpec::default())
            .unwrap()
            .oh,
    ];
    for i in 0..3 {
        let below = chain[i].digest;
        let st = s.stage().unwrap();
        fs::write(st.payload(), format!("{i}: ../../{}", below.sharded_path())).unwrap();
        let scan = ScanSpec {
            candidates: [below].into(),
            ..Default::default()
        };
        chain.push(s.commit(&st, &scan).unwrap().oh);
    }
    let all: std::collections::BTreeSet<Oh> = chain.iter().copied().collect();
    // Without the last one, each is kept by the next.
    let most = chain[..3].iter().copied().collect();
    let kept = s.forget(&most, false, false).unwrap();
    for i in 0..3 {
        assert_eq!(kept[&chain[i]], [chain[i + 1]]);
        assert!(s.has_object(&chain[i]));
    }
    let done = s.forget(&all, false, false).unwrap();
    assert!(done.values().all(Vec::is_empty), "{done:?}");
    assert!(!all.iter().any(|oh| s.has_object(oh)));
}

#[test]
fn a_file_referenced_under_a_name() {
    use xin_store::Referenced;
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let file = fs::canonicalize(tmp.path()).unwrap().join("r.txt");
    fs::write(&file, "R\n").unwrap();
    let pin = Node::file(false, b"R\n").oh();
    let Ok((a, how)) = s.reference(&file, Some("a.txt"), Some(&pin)).unwrap() else {
        panic!()
    };
    assert_eq!(how, Referenced::Rehashed);
    let Ok((b, how)) = s.reference(&file, Some("b.txt"), Some(&pin)).unwrap() else {
        panic!()
    };
    assert_eq!(how, Referenced::Unchanged);
    // Both names of the same data stay, each alone in its directory.
    for (oh, name) in [(&a, "a.txt"), (&b, "b.txt")] {
        assert_eq!(
            *oh,
            Node::dir([(name.as_bytes().to_vec(), Node::file(false, b"R\n"))])
                .unwrap()
                .oh()
        );
        assert_eq!(s.reference_path(oh).as_deref(), Some(&*file));
        let at = s.object_path(oh);
        assert_eq!(fs::read_dir(&at).unwrap().count(), 1);
        assert_eq!(fs::canonicalize(at.join(name)).unwrap(), file);
        assert_eq!(
            s.mount(oh).unwrap(),
            (file.clone(), format!("{}/{name}", oh.digest.sharded_path()))
        );
        assert_eq!(s.reference_changed(oh).unwrap(), None);
    }

    // Copied into another store, the object has the file itself.
    let other = Store::init(&tmp.path().join("other"), InitOptions::default()).unwrap();
    other.copy_closure_from(&s, [a]).unwrap();
    let copy = other.object_path(&a).join("a.txt");
    assert!(fs::symlink_metadata(&copy).unwrap().is_file());

    // New content: noticed, and once accepted, both old names go; the data is never touched.
    fs::write(&file, "R2\n").unwrap();
    let c = s.reference_changed(&a).unwrap().unwrap();
    assert_eq!((c.pinned, c.now), (pin, Node::file(false, b"R2\n").oh()));
    assert!(
        s.reference(&file, Some("a.txt"), Some(&pin))
            .unwrap()
            .is_err()
    );
    let Ok((a2, _)) = s.reference(&file, Some("a.txt"), None).unwrap() else {
        panic!()
    };
    assert_eq!(
        s.references().unwrap().into_keys().collect::<Vec<_>>(),
        [a2]
    );
    assert!(!s.has_object(&a) && !s.has_object(&b));
    s.gc(&GcOptions::default()).unwrap();
    assert!(s.references().unwrap().is_empty());
    assert_eq!(fs::read_to_string(&file).unwrap(), "R2\n");
}

#[test]
fn ingest_tracks_files_one_by_one() {
    // D-62: a changed file is read and copied; the others keep their hash and are
    // hard links of the previous object's files.
    use xin_store::Ingested;
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let data = tmp.path().join("data");
    fs::create_dir_all(data.join("sub")).unwrap();
    fs::write(data.join("big.bin"), vec![7u8; 100_000]).unwrap();
    fs::write(data.join("sub/a.txt"), "a").unwrap();
    let (oh1, _) = s.ingest(&data).unwrap();

    // A touch: re-read, same content, still the same object.
    let f = fs::File::options()
        .write(true)
        .open(data.join("sub/a.txt"))
        .unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
        .unwrap();
    drop(f);
    assert_eq!(s.ingest(&data).unwrap(), (oh1, Ingested::Cached));

    fs::write(data.join("sub/a.txt"), "b").unwrap();
    let scan = xin_store::ingest::scan(&data, &Default::default()).unwrap();
    let (oh2, how) = s.ingest(&data).unwrap();
    assert_eq!((oh2, how), (scan.node.oh(), Ingested::Copied));
    let (o1, o2) = (s.object_path(&oh1), s.object_path(&oh2));
    assert_eq!(
        fs::metadata(o1.join("big.bin")).unwrap().ino(),
        fs::metadata(o2.join("big.bin")).unwrap().ino(),
        "unchanged: linked"
    );
    assert_ne!(
        fs::metadata(o2.join("big.bin")).unwrap().ino(),
        fs::metadata(data.join("big.bin")).unwrap().ino()
    );
    assert_eq!(fs::read_to_string(o2.join("sub/a.txt")).unwrap(), "b");
    assert_eq!(fs::read_to_string(o1.join("sub/a.txt")).unwrap(), "a");
    assert_eq!(xin_store::hash_path(&o2).unwrap().oh(), oh2);

    // Only the changed file is read when the cache knows the rest.
    let cache = |p: &Path| {
        let scan = xin_store::ingest::scan(p, &Default::default()).unwrap();
        scan.files
    };
    let prev = cache(&data);
    fs::write(data.join("sub/new.txt"), "n").unwrap();
    let scan = xin_store::ingest::scan(&data, &prev).unwrap();
    assert_eq!(scan.read, vec![b"sub/new.txt".to_vec()]);
    let (changed, added, removed) = scan.changes(&prev);
    assert!(changed.is_empty() && removed.is_empty());
    assert_eq!(added, vec![b"sub/new.txt".to_vec()]);

    // Back to the first content: the object is there already.
    fs::remove_file(data.join("sub/new.txt")).unwrap();
    fs::write(data.join("sub/a.txt"), "a").unwrap();
    assert_eq!(s.ingest(&data).unwrap(), (oh1, Ingested::Copied));
    assert_eq!(s.ingest(&data).unwrap(), (oh1, Ingested::Cached));
}

#[test]
fn references_pin_and_check() {
    // D-62: the data stays where it is; a stub and a manifest make it an object.
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let data = tmp.path().join("raw");
    fs::create_dir_all(data.join("run1")).unwrap();
    fs::write(data.join("run1/a.fq"), "ACGT").unwrap();
    fs::write(data.join("b.fq"), "TTTT").unwrap();

    let Ok((oh, how)) = s.reference(&data, None, None).unwrap() else {
        panic!()
    };
    assert_eq!(
        (oh, how),
        (
            xin_store::hash_path(&data).unwrap().oh(),
            Referenced::Pinned
        )
    );
    assert!(s.has_object(&oh) && s.available(&oh) && s.is_reference(&oh));
    assert_eq!(
        fs::read_link(s.object_path(&oh)).unwrap(),
        fs::canonicalize(&data).unwrap()
    );
    assert_eq!(
        s.mount_source(&oh).unwrap(),
        fs::canonicalize(&data).unwrap()
    );
    assert_eq!(
        s.references().unwrap().into_keys().collect::<Vec<_>>(),
        vec![oh]
    );
    assert_eq!(
        s.reference(&data, None, Some(&oh)).unwrap(),
        Ok((oh, Referenced::Unchanged))
    );

    // A touch: read again, same content.
    let f = fs::File::options()
        .write(true)
        .open(data.join("b.fq"))
        .unwrap();
    f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
        .unwrap();
    drop(f);
    assert_eq!(s.reference_changed(&oh).unwrap(), None);
    assert_eq!(
        s.reference(&data, None, Some(&oh)).unwrap(),
        Ok((oh, Referenced::Rehashed))
    );
    assert_eq!(
        s.reference(&data, None, Some(&oh)).unwrap(),
        Ok((oh, Referenced::Unchanged))
    );

    // A change: an error naming the files, for as long as the pin stands.
    fs::write(data.join("run1/a.fq"), "ACGA").unwrap();
    fs::write(data.join("c.fq"), "C").unwrap();
    for _ in 0..2 {
        let Err(c) = s.reference(&data, None, Some(&oh)).unwrap() else {
            panic!()
        };
        assert_eq!(
            (c.pinned, c.changed.clone(), c.added.clone()),
            (oh, vec![b"run1/a.fq".to_vec()], vec![b"c.fq".to_vec()])
        );
        assert_eq!(c.describe(), "2 files (changed: run1/a.fq; added: c.fq)");
        let d = c.details();
        assert_eq!(d.len(), 4, "{d:?}");
        insta::allow_duplicates! {
            snap!(d[1..].join("\n"), @"
            pinned   oh_[hash], now oh_[hash]
            changed  run1/a.fq  4 B, same size, modified [time] → [time] UTC
            added    c.fq  1 B, modified [time] UTC
            ");
        }
        assert_eq!(
            d[0],
            format!("  data     {}", fs::canonicalize(&data).unwrap().display())
        );
        assert!(
            d[1].starts_with("  pinned   oh_") && d[1].contains(", now oh_"),
            "{d:?}"
        );
        assert!(
            d[2].starts_with("  changed  run1/a.fq  4 B, same size, modified 20")
                && d[2].ends_with(" UTC"),
            "{d:?}"
        );
        assert!(
            d[3].starts_with("  added    c.fq  1 B, modified 20"),
            "{d:?}"
        );
    }
    let changed = s.reference_changed(&oh).unwrap().unwrap();
    assert_eq!(changed.changed, vec![b"run1/a.fq".to_vec()]);
    // Unpinned (the caller drops the lock entry): the new content is pinned.
    let Ok((oh2, Referenced::Pinned)) = s.reference(&data, None, None).unwrap() else {
        panic!()
    };
    assert_ne!(oh2, oh);
    assert!(
        s.is_reference(&oh2) && !s.is_reference(&oh) && !s.has_object(&oh),
        "the old content is gone: so is its stub"
    );

    // GC removes stubs and records, never the data.
    let r = s.gc(&GcOptions::default()).unwrap();
    assert_eq!(r.deleted, vec![(oh2, 0)]);
    assert!(r.dead_ingests.is_empty());
    assert!(!s.has_object(&oh2) && !s.is_reference(&oh2) && s.references().unwrap().is_empty());
    assert_eq!(fs::read_to_string(data.join("c.fq")).unwrap(), "C");
}

#[test]
fn producers_index() {
    use xin_store::Producer;
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let out = s
        .commit(&{ stage_dir(&s, "same output") }, &ScanSpec::default())
        .unwrap()
        .oh;
    let ih = |n: &[u8]| Ih::new(xin_store::Digest::of(n));
    // Two different jobs with identical output (early cutoff), and a conflicting claim.
    s.claim(&ih(b"job1"), &[("out".into(), out)].into(), None)
        .unwrap();
    s.claim(&ih(b"job2"), &[("out".into(), out)].into(), None)
        .unwrap();
    let other = s
        .commit(&{ stage_dir(&s, "other") }, &ScanSpec::default())
        .unwrap()
        .oh;
    s.claim(&ih(b"job1"), &[("out".into(), other)].into(), None)
        .unwrap();

    let mut want = vec![Producer::Job(ih(b"job1")), Producer::Job(ih(b"job2"))];
    want.sort();
    assert_eq!(s.producers(&out).unwrap(), want);
    assert_eq!(
        s.producers(&other).unwrap(),
        vec![Producer::Job(ih(b"job1"))],
        "alternate claims count"
    );

    let data = tmp.path().join("data.tsv");
    fs::write(&data, "x").unwrap();
    let (ing, _) = s.ingest(&data).unwrap();
    let p = s.producers(&ing).unwrap();
    assert!(
        matches!(&p[..], [Producer::Ingest { path, .. }] if path.as_slice() == data.as_os_str().as_encoded_bytes()),
        "{p:?}"
    );
    assert!(s.exec_records(&ih(b"job1")).unwrap().is_empty());
}

/// Move HEAD to `snap` a little later than the last move: history orders its entries by their
/// time in milliseconds, so two moves in the same millisecond would come out in either order.
fn advance(s: &Store, snap: &Snap) {
    std::thread::sleep(std::time::Duration::from_millis(2));
    s.advance_head(snap).unwrap();
}

#[test]
fn snapshots_history_bookmarks() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    assert_eq!(s.head().unwrap(), None);
    let a = s
        .put_snapshot(&Value::object([("v", Value::Int(1)), ("n", Value::Int(1))]))
        .unwrap();
    let b = s
        .put_snapshot(&Value::object([("v", Value::Int(1)), ("n", Value::Int(2))]))
        .unwrap();
    advance(&s, &a);
    advance(&s, &b);
    advance(&s, &a); // e.g. a rollback: history keeps all three
    assert_eq!(s.head().unwrap(), Some(a));
    let h: Vec<Snap> = s.history().unwrap().iter().map(|e| e.snap).collect();
    assert_eq!(h, vec![a, b, a]);
    assert_eq!(
        s.snapshot_record(&b).unwrap(),
        Value::object([("v", Value::Int(1)), ("n", Value::Int(2))])
    );
    // Merged with its result (D-53): none yet.
    let Value::Object(m) = s.snapshot(&b).unwrap() else {
        panic!()
    };
    assert_eq!(
        (&m["finished"], &m["jobs"]),
        (&Value::Bool(false), &Value::object::<&str>([]))
    );
    let result = Value::object([
        ("jobs", Value::object([("j", Value::str("x"))])),
        ("config_after", Value::Null),
    ]);
    s.put_snapshot_result(&b, &result).unwrap();
    let Value::Object(m) = s.snapshot(&b).unwrap() else {
        panic!()
    };
    assert_eq!(
        (&m["finished"], &m["jobs"], &m["n"]),
        (
            &Value::Bool(true),
            &Value::object([("j", Value::str("x"))]),
            &Value::Int(2)
        )
    );

    s.set_bookmark("submitted-v1", &b).unwrap();
    assert_eq!(s.bookmark("submitted-v1").unwrap(), Some(b));
    assert_eq!(
        s.bookmarks().unwrap(),
        vec![("submitted-v1".to_string(), b)]
    );
    assert!(s.set_bookmark("../x", &b).is_err());
    assert!(s.delete_bookmark("submitted-v1").unwrap());
    assert_eq!(s.bookmark("submitted-v1").unwrap(), None);

    let cfg = s.put_bytes_object(b"{\"xin\":1}").unwrap();
    assert_eq!(fs::read(s.object_path(&cfg)).unwrap(), b"{\"xin\":1}");
}

#[test]
fn gc_deletes_ingests_still_at_their_source() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let dir = tmp.path().join("raw");
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("a.txt"), "a\n").unwrap();
    fs::write(dir.join("sub/b.txt"), "b\n").unwrap();
    symlink("a.txt", dir.join("link")).unwrap();
    let (unchanged, _) = s.ingest(&dir).unwrap();
    let file = tmp.path().join("one.txt");
    fs::write(&file, "one\n").unwrap();
    let (gone, _) = s.ingest(&file).unwrap();
    fs::remove_file(&file).unwrap();
    // Same content, but a new stat: nothing is read, so it counts as changed.
    let touched_path = tmp.path().join("two.txt");
    fs::write(&touched_path, "two\n").unwrap();
    let (touched, _) = s.ingest(&touched_path).unwrap();
    fs::remove_file(&touched_path).unwrap();
    fs::write(&touched_path, "two\n").unwrap();
    // A file added to an ingested directory.
    let grown_dir = tmp.path().join("grown");
    fs::create_dir_all(&grown_dir).unwrap();
    fs::write(grown_dir.join("x"), "x\n").unwrap();
    let (grown, _) = s.ingest(&grown_dir).unwrap();
    fs::write(grown_dir.join("y"), "y\n").unwrap();

    let r = s.gc(&GcOptions::default()).unwrap();
    assert_eq!(r.ingests_at_source, 1);
    assert_eq!(
        r.deleted.iter().map(|(o, _)| *o).collect::<Vec<_>>(),
        vec![unchanged]
    );
    let mut kept: Vec<Oh> = r.dead_ingests.iter().map(|d| d.oh).collect();
    kept.sort();
    let mut want = vec![gone, touched, grown];
    want.sort();
    assert_eq!(kept, want);
    assert!(!s.has_object(&unchanged));
    assert!(s.has_object(&gone) && s.has_object(&touched) && s.has_object(&grown));
    // Ingesting it again gives it back.
    assert_eq!(s.ingest(&dir).unwrap(), (unchanged, Ingested::Copied));
}

#[test]
fn gc_keeps_what_snapshots_need() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let claim = |marker: &str, refs: &[Oh]| -> (Ih, Oh) {
        let st = s.stage().unwrap();
        let p = st.payload();
        fs::create_dir(&p).unwrap();
        fs::write(p.join("data.tsv"), marker).unwrap();
        for (i, r) in refs.iter().enumerate() {
            symlink(
                format!("../../{}/data.tsv", r.digest.sharded_path()),
                p.join(format!("ref{i}")),
            )
            .unwrap();
        }
        let spec = ScanSpec {
            candidates: refs.iter().map(|r| r.digest).collect(),
            ..Default::default()
        };
        let oh = s.commit(&st, &spec).unwrap().oh;
        let ih = s
            .put_recipe(&Value::object([
                ("v", Value::Int(1)),
                ("m", Value::str(marker)),
            ]))
            .unwrap();
        s.claim(&ih, &[("out".to_owned(), oh)].into(), None)
            .unwrap();
        (ih, oh)
    };
    let dep = s
        .commit(&stage_dir(&s, "dep"), &ScanSpec::default())
        .unwrap()
        .oh;
    let (ih_live, live) = claim("live", &[dep]);
    let (ih_old, old) = claim("old", &[]);
    let data = tmp.path().join("raw.txt");
    fs::write(&data, "raw data\n").unwrap();
    let (ingested, _) = s.ingest(&data).unwrap();
    let graph = s.put_bytes_object(b"{\"xin\":1}").unwrap();
    let job = |ih: Ih, oh: Oh| {
        Value::object([
            ("state", Value::str("built")),
            ("ih", Value::id(ih)),
            ("outputs", Value::object([("out", Value::id(oh))])),
        ])
    };
    let snap = s
        .put_snapshot(&Value::object([
            ("v", Value::Int(1)),
            ("graph", Value::id(graph)),
            ("config_before", Value::Null),
        ]))
        .unwrap();
    s.put_snapshot_result(
        &snap,
        &Value::object([
            ("config_after", Value::Null),
            ("jobs", Value::object([("a", job(ih_live, live))])),
        ]),
    )
    .unwrap();
    s.advance_head(&snap).unwrap();
    // A kept failure and an unused Nix root.
    s.keep_failed(s.stage().unwrap(), &ih_old, "1-x", "out")
        .unwrap();
    let nix_root = s
        .root()
        .join("roots/nix/0123456789abcdfghijklmnpqrsvwxyz-unused");
    fs::create_dir_all(nix_root.parent().unwrap()).unwrap();
    symlink(
        "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-unused",
        &nix_root,
    )
    .unwrap();

    // Another process with the store open: no GC.
    let other = Store::open(s.root(), None).unwrap();
    assert!(matches!(
        s.gc(&GcOptions::default()).as_context(),
        Err(StoreError::InUse(1))
    ));
    drop(other);

    // The ingest's source has changed since: the store's copy may be the only one.
    fs::write(&data, "edited\n").unwrap();
    let dry = s
        .gc(&GcOptions {
            dry_run: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        dry.deleted.iter().map(|(o, _)| *o).collect::<Vec<_>>(),
        vec![old]
    );
    assert_eq!(dry.ingests_at_source, 0);
    assert_eq!(
        dry.dead_ingests.iter().map(|d| d.oh).collect::<Vec<_>>(),
        vec![ingested]
    );
    assert_eq!(
        dry.dead_ingests[0].sources[0].0,
        data.as_os_str().as_encoded_bytes()
    );
    let made = s.history().unwrap()[0].time_ms;
    assert_eq!(
        dry.kept
            .iter()
            .map(|(t, snap, _)| (*t, *snap))
            .collect::<Vec<_>>(),
        [(made, snap)]
    );
    assert!(s.has_object(&old), "a dry run deletes nothing");

    let r = s.gc(&GcOptions::default()).unwrap();
    assert_eq!(r.deleted.len(), 1);
    assert_eq!(r.live_objects, 3, "live, its dependency, the graph");
    assert_eq!(
        r.nix_released,
        vec!["0123456789abcdfghijklmnpqrsvwxyz-unused".to_owned()]
    );
    assert!(!s.has_object(&old) && !s.object_path(&old).exists());
    assert!(
        s.has_object(&live)
            && s.has_object(&dep)
            && s.has_object(&graph)
            && s.has_object(&ingested)
    );
    assert!(fs::symlink_metadata(&nix_root).is_err());
    // Failed attempts are not GC's: `gc_failed` deletes them.
    assert_eq!(s.list_failed().unwrap().len(), 1);
    assert_eq!(s.gc_failed(true).unwrap(), 1);
    assert_eq!(
        s.list_failed().unwrap().len(),
        1,
        "a dry run deletes nothing"
    );
    assert_eq!(s.gc_failed(false).unwrap(), 1);
    assert!(s.list_failed().unwrap().is_empty());
    assert!(!s.root().join(xin_store::gc::GC_LOCK).exists());
    // The realisation survives: a later build of `old` is a rebuild, not a new job.
    assert!(s.lookup(&ih_old).unwrap().is_some());

    let r = s
        .gc(&GcOptions {
            snapshots: xin_store::Snapshots::Prune(Default::default()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        r.deleted.iter().map(|(o, _)| *o).collect::<Vec<_>>(),
        vec![ingested]
    );
    assert!(!s.has_object(&ingested));
    // Its ingest cache entry no longer short-cuts: ingesting copies again.
    fs::write(&data, "raw data\n").unwrap();
    assert_eq!(s.ingest(&data).unwrap(), (ingested, Ingested::Copied));

    // A gc.lock left by a crashed GC on this host doesn't block opening the store.
    let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    let stale = Value::object([
        ("host", Value::str(host.trim())),
        ("boot_id", Value::str(boot.trim())),
        ("pid", Value::Int(999_999_999)),
        ("since", Value::Int(0)),
    ]);
    fs::write(s.root().join(xin_store::gc::GC_LOCK), stale.pretty()).unwrap();
    let again = Store::open(s.root(), None).unwrap();
    assert!(again.writable());
    drop(again);
    s.gc(&GcOptions::default()).unwrap();
}

fn shared_store(dir: &Path) -> Store {
    Store::init(
        &dir.join("shared"),
        InitOptions {
            shared: true,
            ..Default::default()
        },
    )
    .unwrap()
}

/// Commit a directory object whose `data.tsv` holds `marker` and which references `refs`.
fn commit_with_refs(s: &Store, marker: &str, refs: &[Oh]) -> Oh {
    let st = s.stage().unwrap();
    let p = st.payload();
    fs::create_dir(&p).unwrap();
    fs::write(p.join("data.tsv"), marker).unwrap();
    for (i, r) in refs.iter().enumerate() {
        symlink(
            format!("../../{}/data.tsv", r.digest.sharded_path()),
            p.join(format!("ref{i}")),
        )
        .unwrap();
    }
    let spec = ScanSpec {
        candidates: refs.iter().map(|r| r.digest).collect(),
        ..Default::default()
    };
    s.commit(&st, &spec).unwrap().oh
}

#[test]
fn opening_declared_stores() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let project = Store::init(&tmp.path().join("proj/.xin/store"), InitOptions::default()).unwrap();
    let decl = |name: &str, path: &Path, id: Option<&str>| Attachment {
        name: name.into(),
        store_id: id.map(str::to_owned),
        path: path.to_owned(),
    };
    let id = shared.header().store_id.clone();
    let open = open_attached(&project, &[decl("genomes", shared.root(), Some(&id))]).unwrap();
    assert_eq!(
        (open[0].0.as_str(), &open[0].1.header().store_id),
        ("genomes", &id)
    );
    assert_eq!(
        open_attached(&project, &[decl("genomes", shared.root(), None)])
            .unwrap()
            .len(),
        1,
        "the id is optional"
    );

    // A different store at the declared path is an error, never a silent switch.
    let wrong = decl(
        "genomes",
        shared.root(),
        Some("00000000-0000-4000-8000-000000000000"),
    );
    assert!(matches!(
        open_attached(&project, &[wrong]).as_context(),
        Err(StoreError::WrongStore { .. })
    ));
    // The same store twice, or the project store itself.
    let twice = [
        decl("a", shared.root(), None),
        decl("b", shared.root(), None),
    ];
    snap!(open_attached(&project, &twice).unwrap_err().to_string(), @r#"stores "a" and "b" are the same store ([uuid]) at different paths; declare both with the same path to use the two names for it"#);
    snap!(open_attached(&project, &[decl("me", project.root(), None)]).unwrap_err().to_string(), @r#"store "me" is the project store itself"#);
    let twice = [
        decl("a", shared.root(), None),
        decl("b", shared.root(), None),
    ];
    assert!(
        open_attached(&project, &twice)
            .unwrap_err()
            .to_string()
            .contains("same store")
    );
    assert!(
        open_attached(&project, &[decl("me", project.root(), None)])
            .unwrap_err()
            .to_string()
            .contains("project store itself")
    );
    // Missing: says what to do.
    let gone = open_attached(&project, &[decl("x", &tmp.path().join("nope"), None)]).unwrap_err();
    snap!(gone.to_string(), @r#"store "x" is not at [tmp]/nope: nothing is there (moved, or its disk not mounted?). If it moved, change its path in xin.project.store("x", …) in the program, then run `xin store attach`"#);
    // Given as `<project>/../x`: said as the path it means.
    let up = tmp.path().join("p/../nope");
    let gone = open_attached(&project, &[decl("x", &up, None)]).unwrap_err();
    let want = format!("not at {}:", tmp.path().join("nope").display());
    assert!(gone.to_string().contains(&want), "{gone}");
    // Something else there.
    let other = tmp.path().join("other");
    fs::create_dir_all(&other).unwrap();
    let wrong = open_attached(&project, &[decl("x", &other, None)]).unwrap_err();
    assert!(
        wrong
            .to_string()
            .contains("what is there is not a xin store"),
        "{wrong}"
    );
}

/// A project root's lock file is made read-only: threads that race to make it all lock it
/// (`xin build` glues placed jobs into a store from several threads).
#[test]
fn threads_racing_to_make_a_project_roots_lock_all_get_it() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let threads = 8;
    for round in 0..50 {
        let root = ProjectRoot {
            project: format!("11111111-1111-4111-8111-{round:012}"),
            path: b"/p".to_vec(),
            host: "h".into(),
            uid: 1,
            updated: 1,
            objects: Default::default(),
        };
        let start = std::sync::Barrier::new(threads);
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    start.wait();
                    shared.set_project_root(&root).unwrap();
                });
            }
        });
    }
    assert_eq!(shared.project_roots().unwrap().len(), 50);
}

#[test]
fn shared_store_gc_honours_project_and_temp_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let project = Store::init(&tmp.path().join("proj/.xin/store"), InitOptions::default()).unwrap();
    let dep = commit_with_refs(&shared, "dep", &[]);
    let used = commit_with_refs(&shared, "used", &[dep]);
    let unused = commit_with_refs(&shared, "unused", &[]);
    let in_flight = commit_with_refs(&shared, "in flight", &[]);
    let stale_only = commit_with_refs(&shared, "stale", &[]);

    // Shared stores are closure-complete: no glue in them.
    assert!(shared.add_glue(&used, &project).is_err());

    // The project uses `used`: stubs for its whole closure, then a root.
    assert!(project.glue_closure(&shared, &[used]).unwrap());
    assert!(project.is_glue(&used) && project.is_glue(&dep) && project.available(&dep));
    assert_eq!(project.stubs_into(&shared).unwrap(), [used, dep].into());
    assert_eq!(
        project
            .refresh_root_in(&shared, Path::new("/somewhere/proj"), &Default::default())
            .unwrap(),
        2
    );
    let roots = shared.project_roots().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].project, project.header().store_id);
    assert_eq!(roots[0].path, b"/somewhere/proj");

    // An old root of a project nobody has seen for a year: reported, still honoured.
    let old = ProjectRoot {
        project: "11111111-1111-4111-8111-111111111111".into(),
        path: b"/gone".to_vec(),
        host: "elsewhere".into(),
        uid: 4242,
        updated: 1,
        objects: [stale_only].into(),
    };
    shared.set_project_root(&old).unwrap();

    // Another process is about to use `in_flight`; its lease doesn't block the GC.
    let user = Store::open(shared.root(), None).unwrap();
    user.protect([in_flight]).unwrap();
    let r = shared.gc(&GcOptions::default()).unwrap();
    assert_eq!(
        r.deleted.iter().map(|(o, _)| *o).collect::<Vec<_>>(),
        vec![unused]
    );
    assert_eq!(r.temp_roots, 1);
    assert_eq!(r.project_roots.len(), 2);
    assert_eq!(
        r.project_roots
            .iter()
            .filter(|x| x.stale)
            .map(|x| x.root.project.as_str())
            .collect::<Vec<_>>(),
        vec![old.project.as_str()]
    );
    assert!(
        shared.has_object(&in_flight)
            && shared.has_object(&used)
            && shared.has_object(&dep)
            && shared.has_object(&stale_only)
    );

    // The lease ends: its temp roots go with it.
    drop(user);
    let r = shared.gc(&GcOptions::default()).unwrap();
    assert_eq!(
        r.deleted.iter().map(|(o, _)| *o).collect::<Vec<_>>(),
        vec![in_flight]
    );

    // Unrooting the old project frees what only it kept.
    assert!(shared.remove_project_root(&old.project).unwrap());
    assert!(shared.remove_project_root("../../etc").is_err());
    shared.gc(&GcOptions::default()).unwrap();
    assert!(!shared.has_object(&stale_only) && shared.has_object(&used));

    // The project's own GC drops stubs no snapshot needs (they are not "ingested
    // data"), and the refreshed root releases them in the shared store.
    let r = project.gc(&GcOptions::default()).unwrap();
    assert_eq!(r.deleted.len(), 2);
    assert!(r.dead_ingests.is_empty());
    assert_eq!(
        project
            .refresh_root_in(&shared, Path::new("/somewhere/proj"), &Default::default())
            .unwrap(),
        0
    );
    assert!(shared.project_roots().unwrap().is_empty());
    shared.gc(&GcOptions::default()).unwrap();
    assert!(!shared.has_object(&used) && !shared.has_object(&dep));
}

/// D-152: glueing roots the objects in the shared store before it makes the stubs, so a
/// process that dies before refreshing the root (killed, interrupted) leaves nothing a GC there
/// may take from under the project's stubs. A refresh folds what was glued into the root.
#[test]
fn glued_objects_are_rooted_before_any_refresh() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let dep = commit_with_refs(&shared, "dep", &[]);
    let used = commit_with_refs(&shared, "used", &[dep]);
    let unused = commit_with_refs(&shared, "unused", &[]);
    let proj = tmp.path().join("proj/.xin/store");
    let project = Store::init(&proj, InitOptions::default()).unwrap();
    let id = project.header().store_id.clone();

    // A build glues `used` through its own handle on the shared store, then dies: its temp
    // roots go with its lease, and it never refreshed the root.
    let theirs = Store::open(shared.root(), None).unwrap();
    assert!(project.glue_closure(&theirs, &[used]).unwrap());
    drop(theirs);
    drop(project);
    let journal = shared.root().join(format!("roots/{id}.add"));
    assert!(journal.exists());
    let roots = shared.project_roots().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].objects, [used, dep].into());

    let r = shared.gc(&GcOptions::default()).unwrap();
    assert_eq!(
        r.deleted.iter().map(|(o, _)| *o).collect::<Vec<_>>(),
        vec![unused]
    );
    let project = Store::open(&proj, None).unwrap();
    assert!(project.available(&used) && project.available(&dep));

    // A refresh writes the stubs into the root and drops the journal.
    assert_eq!(
        project
            .refresh_root_in(&shared, Path::new("/somewhere/proj"), &Default::default())
            .unwrap(),
        2
    );
    assert!(!journal.exists());
    let roots = shared.project_roots().unwrap();
    assert_eq!(roots[0].objects, [used, dep].into());
    assert_eq!(roots[0].path, b"/somewhere/proj");

    // Glued again after that refresh: rooted again, by the journal.
    let other = commit_with_refs(&shared, "other", &[]);
    assert!(project.glue_closure(&shared, &[other]).unwrap());
    assert_eq!(
        shared.project_roots().unwrap()[0].objects,
        [used, dep, other].into()
    );

    // Unrooting removes the journal too: everything may go.
    assert!(shared.remove_project_root(&id).unwrap());
    assert!(!journal.exists() && shared.project_roots().unwrap().is_empty());
    drop(project);
    shared.gc(&GcOptions::default()).unwrap();
    for oh in [used, dep, other] {
        assert!(!shared.has_object(&oh));
    }
}

#[test]
fn glue_of_a_collected_object_fails_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let project = Store::init(&tmp.path().join("proj/.xin/store"), InitOptions::default()).unwrap();
    let gone = commit_with_refs(&shared, "gone", &[]);
    shared.gc(&GcOptions::default()).unwrap();
    assert!(!project.glue_closure(&shared, &[gone]).unwrap());
    assert!(!project.is_glue(&gone));
}

#[test]
fn protect_waits_for_a_running_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let oh = commit_with_refs(&shared, "x", &[]);
    // A live GC: this very process holds the lock.
    let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    let lock = shared.root().join(xin_store::gc::GC_LOCK);
    let info = Value::object([
        ("host", Value::str(host.trim())),
        ("boot_id", Value::str(boot.trim())),
        ("pid", Value::Int(i64::from(std::process::id()))),
        ("since", Value::Int(0)),
    ]);
    fs::write(&lock, info.pretty()).unwrap();
    // Opening a shared store doesn't wait for the GC ...
    let user = Store::open(shared.root(), None).unwrap();
    assert!(user.writable());
    let remover = std::thread::spawn({
        let lock = lock.clone();
        move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            fs::remove_file(lock).unwrap();
        }
    });
    // ... but using an object does: our temp root is written first, then we wait.
    let t0 = std::time::Instant::now();
    user.protect([oh]).unwrap();
    assert!(t0.elapsed() >= std::time::Duration::from_millis(250));
    remover.join().unwrap();
    // Protecting again is free (no second line, no waiting).
    user.protect([oh]).unwrap();
    let roots: Vec<_> = fs::read_dir(shared.root().join("tmp"))
        .unwrap()
        .filter_map(|e| fs::read_to_string(e.unwrap().path().join("roots")).ok())
        .collect();
    // One line in the committer's lease, one in ours.
    assert_eq!(roots, vec![format!("{oh}\n"); 2]);
}

/// D-146: glued objects count as referrers for `forget`, and a forgotten stub keeps its
/// manifest here (it lived in the store the stub pointed into), as an object of our own does.
#[test]
fn forget_sees_glue_stubs() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let project = Store::init(&tmp.path().join("proj/.xin/store"), InitOptions::default()).unwrap();
    let dep = commit_with_refs(&shared, "dep", &[]);
    let user = commit_with_refs(&shared, "user", &[dep]);
    assert!(project.glue_closure(&shared, &[user]).unwrap());
    assert!(project.is_glue(&dep) && project.is_glue(&user));
    let set = |ids: &[Oh]| {
        ids.iter()
            .copied()
            .collect::<std::collections::BTreeSet<Oh>>()
    };

    // The glued user still refers to dep: dep stays.
    assert_eq!(
        project.forget(&set(&[dep]), false, false).unwrap()[&dep],
        vec![user]
    );
    assert!(project.available(&dep));

    // The user goes: its manifest stays here, so its references are still known.
    let done = project.forget(&set(&[user]), false, false).unwrap();
    assert!(done[&user].is_empty(), "{done:?}");
    assert!(!project.available(&user));
    assert_eq!(project.refs(&user).unwrap(), vec![dep]);
    assert!(project.manifest_path(&user).exists());
}

#[test]
fn a_commit_replaces_a_glue_stub() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let project = Store::init(&tmp.path().join("proj/.xin/store"), InitOptions::default()).unwrap();
    let dir = commit_with_refs(&shared, "d", &[]);
    let st = shared.stage().unwrap();
    fs::write(st.payload(), "single file").unwrap();
    let file = shared.commit(&st, &ScanSpec::default()).unwrap().oh;
    assert!(project.glue_closure(&shared, &[dir, file]).unwrap());
    // The project is unrooted, so the shared copies go away; its stubs dangle.
    let id = project.header().store_id.clone();
    drop(project);
    assert!(shared.remove_project_root(&id).unwrap());
    shared.gc(&GcOptions::default()).unwrap();
    let project = Store::open(&tmp.path().join("proj/.xin/store"), None).unwrap();
    assert!(project.is_glue(&dir) && !project.available(&dir));
    // Building the same objects at home replaces the stubs.
    assert_eq!(commit_with_refs(&project, "d", &[]), dir);
    let st = project.stage().unwrap();
    fs::write(st.payload(), "single file").unwrap();
    let c = project.commit(&st, &ScanSpec::default()).unwrap();
    assert_eq!(c.oh, file);
    for oh in [dir, file] {
        assert!(!project.is_glue(&oh) && project.has_object(&oh));
    }
}

#[test]
fn a_moved_store_gets_its_glue_back() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let project = Store::init(&tmp.path().join("proj/.xin/store"), InitOptions::default()).unwrap();
    let dep = commit_with_refs(&shared, "dep", &[]);
    let used = commit_with_refs(&shared, "used", &[dep]);
    assert!(project.glue_closure(&shared, &[used]).unwrap());
    let id = shared.header().store_id.clone();
    drop(shared);

    // The store moves: the stubs dangle, and opening it at the old path is an error.
    fs::rename(tmp.path().join("shared"), tmp.path().join("moved")).unwrap();
    assert!(!project.available(&used) && project.is_glue(&used));
    let at = |p: &Path| Attachment {
        name: "lab".into(),
        store_id: Some(id.clone()),
        path: p.to_owned(),
    };
    assert!(open_attached(&project, &[at(&tmp.path().join("shared"))]).is_err());

    // With the new path (in the graph), the stubs are repointed (`xin store attach`).
    let moved = open_attached(&project, &[at(&tmp.path().join("moved"))])
        .unwrap()
        .remove(0)
        .1;
    assert_eq!(project.repoint_glue(&moved).unwrap(), 2);
    assert!(project.available(&used) && project.available(&dep));
    assert_eq!(project.stubs_into(&moved).unwrap(), [used, dep].into());
    assert_eq!(
        project.repoint_glue(&moved).unwrap(),
        0,
        "nothing left to do"
    );

    // A stub whose object is in neither store stays broken.
    let elsewhere = Store::init(&tmp.path().join("elsewhere"), InitOptions::default()).unwrap();
    let lost = commit_with_refs(&elsewhere, "lost", &[]);
    project.add_glue(&lost, &elsewhere).unwrap();
    elsewhere.destroy(false).unwrap();
    assert_eq!(project.repoint_glue(&moved).unwrap(), 0);
    assert!(project.is_glue(&lost) && !project.available(&lost));
}

/// A build that finds an object in a store that moved (its new path declared, `xin store
/// attach` not run yet) repoints the broken stub instead of taking the object for gone.
#[test]
fn glueing_repoints_a_stub_into_a_moved_store() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let project = Store::init(&tmp.path().join("proj/.xin/store"), InitOptions::default()).unwrap();
    let dep = commit_with_refs(&shared, "dep", &[]);
    let used = commit_with_refs(&shared, "used", &[dep]);
    assert!(project.glue_closure(&shared, &[used]).unwrap());
    drop(shared);
    fs::rename(tmp.path().join("shared"), tmp.path().join("moved")).unwrap();
    assert!(!project.available(&used) && !project.available(&dep));

    let moved = Store::open(&tmp.path().join("moved"), None).unwrap();
    assert!(project.glue_closure(&moved, &[used]).unwrap());
    for oh in [used, dep] {
        assert!(project.is_glue(&oh) && project.available(&oh));
    }
    assert_eq!(project.stubs_into(&moved).unwrap(), [used, dep].into());
}

#[test]
fn clones_have_their_own_history() {
    // D-68: a clone opens the project store through a symlink, with its own HEAD and history.
    let tmp = tempfile::tempdir().unwrap();
    let (proj, clone) = (tmp.path().join("p"), tmp.path().join("c"));
    let s = Store::init(&proj.join(".xin/store"), InitOptions::default()).unwrap();
    let snap = |n: i64, oh: Option<Oh>| {
        let id = s
            .put_snapshot(&Value::object([("v", Value::Int(1)), ("n", Value::Int(n))]))
            .unwrap();
        let jobs = match oh {
            Some(oh) => Value::object([(
                "a",
                Value::object([
                    ("state", Value::str("built")),
                    ("outputs", Value::object([("out", Value::id(oh))])),
                ]),
            )]),
            None => Value::object::<&str>([]),
        };
        s.put_snapshot_result(
            &id,
            &Value::object([("config_after", Value::Null), ("jobs", jobs)]),
        )
        .unwrap();
        id
    };
    let a = snap(1, None);
    s.advance_head(&a).unwrap();
    let id = s.new_worktree(&clone).unwrap();
    fs::create_dir_all(clone.join(".xin")).unwrap();
    symlink("../../p/.xin/store", clone.join(".xin/store")).unwrap();
    fs::write(clone.join(".xin/worktree"), format!("{id}\n")).unwrap();

    let c = Store::open(&clone.join(".xin/store"), None).unwrap();
    assert_eq!(c.worktree(), Some(id.as_str()));
    assert_eq!(c.head().unwrap(), None, "a clone starts without a HEAD");
    let only_clone = c
        .commit(&stage_dir(&c, "clone"), &ScanSpec::default())
        .unwrap()
        .oh;
    let b = snap(2, Some(only_clone));
    advance(&c, &a);
    advance(&c, &b);
    assert_eq!(c.head().unwrap(), Some(b));
    assert_eq!(
        s.head().unwrap(),
        Some(a),
        "the project's HEAD is untouched"
    );
    assert_eq!(s.history().unwrap().len(), 1);
    assert_eq!(
        c.history()
            .unwrap()
            .iter()
            .map(|e| e.snap)
            .collect::<Vec<_>>(),
        vec![a, b]
    );
    assert_eq!(s.history_of(Some(&id)).unwrap().len(), 2);
    assert_eq!(
        s.worktrees().unwrap(),
        vec![Worktree {
            id: id.clone(),
            root: Some(clone.clone())
        }]
    );
    // Bookmarks are shared.
    c.set_bookmark("from-clone", &b).unwrap();
    assert_eq!(s.bookmark("from-clone").unwrap(), Some(b));
    c.delete_bookmark("from-clone").unwrap();
    drop(c);

    // GC from the project keeps what the clone's HEAD needs, trimmed too.
    let r = s.gc(&GcOptions::default()).unwrap();
    assert!(r.deleted.is_empty(), "{:?}", r.deleted);
    let r = s
        .gc(&GcOptions {
            snapshots: xin_store::Snapshots::Trim(xin_store::Policy {
                retention: xin_store::Retention {
                    days: None,
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
    assert!(r.deleted.is_empty(), "{:?}", r.deleted);
    assert!(s.has_object(&only_clone));
    assert!(
        r.kept
            .iter()
            .any(|(_, k, why)| *k == b && why.contains(&Keep::Head))
    );
    // `a` is in both histories, and is listed once.
    let mut kept: Vec<_> = r.kept.iter().map(|(_, k, _)| *k).collect();
    kept.sort();
    let mut both = vec![a, b];
    both.sort();
    assert_eq!(kept, both);

    // A bad id is refused, not ignored.
    let file = clone.join(".xin/worktree");
    for bad in ["../x", "0123456789abcde", "0123456789abcdeg"] {
        fs::write(&file, bad).unwrap();
        assert!(Store::open(&clone.join(".xin/store"), None).is_err());
    }
    // Nor one that can't be read: the store would take the clone for the project.
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert!(Store::open(&clone.join(".xin/store"), None).is_err());
}

/// A failed IH's directory is its shortest prefix (8 hex digits or more) no other job of the
/// store shares, the same for all its attempts; `ih` in it names the IH (D-79).
#[test]
fn failed_dirs_are_short() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::init(&tmp.path().join("store"), InitOptions::default()).unwrap();
    let ih = |hex: &str| Ih::parse(&format!("ih_{hex}{}", "0".repeat(64 - hex.len()))).unwrap();
    // A recipe sharing 9 digits with the first IH.
    let (a, b, c) = (ih("a7a8fc301"), ih("a7a8fc3012"), ih("b0"));
    let shard = s.root().join("d/a7");
    fs::create_dir_all(&shard).unwrap();
    fs::write(shard.join(format!("{}.json", b.digest.to_hex())), "{}").unwrap();

    let first = s.keep_failed(s.stage().unwrap(), &a, "1-x", "out").unwrap();
    assert_eq!(first, "failed/a7a8fc3010/1-x");
    assert_eq!(
        s.keep_failed(s.stage().unwrap(), &a, "2-y", "out").unwrap(),
        "failed/a7a8fc3010/2-y"
    );
    assert_eq!(
        s.keep_failed(s.stage().unwrap(), &c, "1-z", "out").unwrap(),
        "failed/b0000000/1-z"
    );
    assert_eq!(s.failed_ih("a7a8fc3010").unwrap(), Some(a));
    assert_eq!(s.failed_ih("a7a8fc30").unwrap(), None);
    let listed: Vec<_> = s
        .list_failed()
        .unwrap()
        .into_iter()
        .map(|(i, _, rel)| (i, rel))
        .collect();
    assert_eq!(listed.len(), 3);
    assert!(listed.contains(&(a, "failed/a7a8fc3010/2-y".into())));

    // Its logs: links into l/, readable from the attempt, left alone when it goes.
    let log_file = tmp.path().join("stderr");
    fs::write(&log_file, "oops\n").unwrap();
    let log = s.put_log_file(&log_file).unwrap();
    s.link_failed_logs(&first, &log, &log).unwrap();

    let stderr_content = s.read_log(&log).unwrap();

    assert_eq!(stderr_content, "oops\n");
    assert_eq!(s.list_failed().unwrap().len(), 3, "logs are not attempts");

    assert_eq!(s.gc_failed(true).unwrap(), 3);
    assert_eq!(s.gc_failed(false).unwrap(), 3);
    assert!(
        s.root()
            .join("l")
            .join(format!("{}.zst", log.digest.sharded_path()))
            .exists(),
        "the log stays"
    );
    assert!(
        fs::read_dir(s.root().join("failed"))
            .unwrap()
            .next()
            .is_none(),
        "directories and ih files are gone"
    );
}

#[test]
fn logs_are_stored_compressed_with_the_read_mode() {
    for read in [ReadPolicy::Group, ReadPolicy::World] {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::init(
            &tmp.path().join("store"),
            InitOptions {
                read,
                ..Default::default()
            },
        )
        .unwrap();
        let src = tmp.path().join("stderr");
        let text = "a line\n".repeat(1000);
        fs::write(&src, &text).unwrap();
        let log = s.put_log_file(&src).unwrap();
        let p = s.log_path(&log);

        assert!(p.to_string_lossy().ends_with(".zst"), "{}", p.display());
        let stored = fs::read(&p).unwrap();
        assert_eq!(&stored[..4], &[0x28, 0xb5, 0x2f, 0xfd], "a zstd frame");
        assert!(
            stored.len() < text.len(),
            "compressed: {} bytes",
            stored.len()
        );
        assert_eq!(mode(&p), read.file_mode(), "{read:?}");
        assert_eq!(s.read_log(&log).unwrap(), text);
        assert!(!src.exists(), "the source is moved, not copied");
        assert!(tmp_is_empty(&s), "no leftovers in the lease");

        // The same content again: the same id, the stored file untouched, the source gone.
        fs::write(&src, &text).unwrap();
        assert_eq!(s.put_log_file(&src).unwrap(), log);
        assert!(!src.exists());
        assert_eq!(fs::read(&p).unwrap(), stored);
        // Other content: another log.
        fs::write(&src, "other\n").unwrap();
        assert_ne!(s.put_log_file(&src).unwrap(), log);
    }
}

#[test]
fn a_job_output_shares_big_files_of_its_inputs() {
    // D-164: a file of an output that is a file of an input object becomes a hard link of it.
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let big: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let tool: Vec<u8> = (0..70_000u32).map(|i| (i % 241) as u8).collect();
    let small = b"tiny but shared";
    let ino = |p: &Path| fs::symlink_metadata(p).unwrap().ino();

    let st = s.stage().unwrap();
    let p = st.payload();
    fs::create_dir(&p).unwrap();
    fs::write(p.join("a.bin"), &big).unwrap();
    fs::write(p.join("tool"), &tool).unwrap();
    fs::set_permissions(p.join("tool"), Permissions::from_mode(0o755)).unwrap();
    fs::write(p.join("small.txt"), small).unwrap();
    let up = s.commit(&st, &ScanSpec::default()).unwrap().oh;
    let up_dir = s.object_path(&up);

    // Referenced data is the user's: never linked (D-18).
    let data = tmp.path().join("data");
    fs::create_dir(&data).unwrap();
    let mut user = big.clone();
    user[0] ^= 1;
    fs::write(data.join("u.bin"), &user).unwrap();
    let Ok((reference, _)) = s.reference(&data, None, None).unwrap() else {
        panic!()
    };

    let st = s.stage().unwrap();
    let p = st.payload();
    fs::create_dir_all(p.join("sub")).unwrap();
    fs::write(p.join("sub/copy.bin"), &big).unwrap();
    fs::write(p.join("tool"), &tool).unwrap(); // not executable here: another file
    fs::write(p.join("small.txt"), small).unwrap();
    fs::write(p.join("u.bin"), &user).unwrap();
    let c = s
        .commit_from(&st, &ScanSpec::default(), &s, &[up, reference])
        .unwrap();
    let out = s.object_path(&c.oh);
    assert_eq!(ino(&out.join("sub/copy.bin")), ino(&up_dir.join("a.bin")));
    assert_eq!(fs::metadata(up_dir.join("a.bin")).unwrap().nlink(), 2);
    assert_ne!(ino(&out.join("tool")), ino(&up_dir.join("tool")));
    assert_ne!(ino(&out.join("small.txt")), ino(&up_dir.join("small.txt")));
    assert_eq!(fs::metadata(data.join("u.bin")).unwrap().nlink(), 1);
    // Nothing about the object changed.
    assert_eq!(xin_store::hash_path(&out).unwrap().oh(), c.oh);
    assert_eq!(mode(&out.join("sub/copy.bin")), mode(&out.join("u.bin")));
    assert_eq!(mtime(&out.join("sub/copy.bin")), NORMALIZED_MTIME);

    // An output that is the file itself.
    let st = s.stage().unwrap();
    fs::write(st.payload(), &big).unwrap();
    let c = s.commit_from(&st, &ScanSpec::default(), &s, &[up]).unwrap();
    assert_eq!(ino(&s.object_path(&c.oh)), ino(&up_dir.join("a.bin")));

    // Without inputs, nothing is shared.
    let st = s.stage().unwrap();
    fs::create_dir(st.payload()).unwrap();
    fs::write(st.payload().join("x.bin"), &big).unwrap();
    let c = s.commit(&st, &ScanSpec::default()).unwrap();
    assert_eq!(
        fs::metadata(s.object_path(&c.oh).join("x.bin"))
            .unwrap()
            .nlink(),
        1
    );
}

/// A store with an object that shares a big file with another (D-164), moved: by renaming,
/// and by copying (another filesystem). Either way it opens at the new path with the same
/// objects, hashes, modes, mtimes and hard links, and nothing is left at the old one.
#[test]
fn a_store_moves_whole() {
    for copying in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let s = new_store(tmp.path());
        let big: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let st = s.stage().unwrap();
        fs::create_dir(st.payload()).unwrap();
        fs::write(st.payload().join("a.bin"), &big).unwrap();
        let up = s.commit(&st, &ScanSpec::default()).unwrap().oh;
        let st = s.stage().unwrap();
        fs::create_dir(st.payload()).unwrap();
        fs::write(st.payload().join("copy.bin"), &big).unwrap();
        let down = s
            .commit_from(&st, &ScanSpec::default(), &s, &[up])
            .unwrap()
            .oh;
        let other = s
            .commit(&stage_dir(&s, "x"), &ScanSpec::default())
            .unwrap()
            .oh;
        let id = s.header().store_id.clone();

        let to = tmp.path().join("elsewhere/moved");
        fs::create_dir(tmp.path().join("elsewhere")).unwrap();
        let moved = if copying {
            s.relocate_copying(&to, &|| false).unwrap()
        } else {
            s.relocate(&to, &|| false).unwrap()
        };
        assert_eq!(matches!(moved, Moved::Copied { .. }), copying, "{moved:?}");
        assert!(!tmp.path().join("store").exists());

        let s = Store::open(&to, Some(&id)).unwrap();
        for oh in [up, down, other] {
            assert!(s.has_object(&oh));
            assert_eq!(xin_store::hash_path(&s.object_path(&oh)).unwrap().oh(), oh);
        }
        let (a, c) = (
            s.object_path(&up).join("a.bin"),
            s.object_path(&down).join("copy.bin"),
        );
        let m = |p: &Path| fs::symlink_metadata(p).unwrap();
        assert_eq!(m(&a).ino(), m(&c).ino(), "the hard link stays one");
        assert_eq!(mtime(&a), NORMALIZED_MTIME);
        assert_eq!(mode(&a) & 0o222, 0, "read-only");
        assert_ne!(mode(&s.object_path(&other).join("sub/run.sh")) & 0o100, 0);
        assert!(!to.join("gc.lock").exists());
        assert_eq!(s.other_leases(), 0, "no lease came along");
    }
}

/// A copy that is stopped is removed; the store stays where it was. A store another process
/// uses doesn't move, nor onto something that exists, nor into itself.
#[test]
fn a_store_move_that_cant_finish_leaves_it_where_it_was() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let oh = s
        .commit(&stage_dir(&s, "x"), &ScanSpec::default())
        .unwrap()
        .oh;
    let to = tmp.path().join("moved");
    let n = std::cell::Cell::new(0);
    let e = s
        .relocate_copying(&to, &|| {
            n.set(n.get() + 1);
            n.get() > 5
        })
        .unwrap_err();
    assert!(e.to_string().contains("stopped"), "{e}");
    assert!(!to.exists());
    let s = Store::open(&tmp.path().join("store"), None).unwrap();
    assert!(s.has_object(&oh));

    let busy = Store::open(&tmp.path().join("store"), None).unwrap();
    let e = s.relocate(&to, &|| false).unwrap_err();
    assert!(e.to_string().contains("in use by 1 other process"), "{e}");
    drop(busy);
    let s = Store::open(&tmp.path().join("store"), None).unwrap();
    fs::create_dir(&to).unwrap();
    assert!(
        s.relocate(&to, &|| false)
            .unwrap_err()
            .to_string()
            .contains("exists")
    );
    let s = Store::open(&tmp.path().join("store"), None).unwrap();
    let inside = tmp.path().join("store/inside");
    assert!(
        s.relocate(&inside, &|| false)
            .unwrap_err()
            .to_string()
            .contains("inside the store")
    );
    assert!(
        Store::open(&tmp.path().join("store"), None)
            .unwrap()
            .has_object(&oh)
    );
}

/// D-42: whoever returns from `protect` may rely on the object, also if another thread asked
/// for it first and still waits for the GC that may have missed it.
#[test]
fn protect_waits_for_a_gc_another_thread_waits_for() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let oh = commit_with_refs(&shared, "x", &[]);
    let user = Store::open(shared.root(), None).unwrap();
    // A GC of another host: it can't be checked, so it counts as running.
    let gc = shared.root().join(xin_store::gc::GC_LOCK);
    fs::write(&gc, "{}").unwrap();
    let written = || {
        fs::read_dir(shared.root().join("tmp"))
            .unwrap()
            .filter_map(|e| fs::read_to_string(e.unwrap().path().join("roots")).ok())
            .any(|t| t.contains(&oh.to_string()))
    };
    let (tx, rx) = mpsc::channel();
    let (first, second) = std::thread::scope(|s| {
        let start = || {
            let (tx, user) = (tx.clone(), &user);
            s.spawn(move || {
                user.protect([oh]).unwrap();
                let _ = tx.send(());
            });
        };
        start();
        let t0 = Instant::now();
        while !written() && t0.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let first = rx.recv_timeout(Duration::from_millis(300));
        start();
        let second = rx.recv_timeout(Duration::from_millis(600));
        fs::remove_file(&gc).unwrap();
        (first, second)
    });
    assert!(first.is_err(), "the first waits for the GC");
    assert!(second.is_err(), "the second returned while the GC runs");
    // Both waited it out: nothing to wait for any more, also while the next GC runs.
    fs::write(&gc, "{}").unwrap();
    user.protect([oh]).unwrap();
}

/// D-42: an object whose temp root couldn't be written is not protected, the second time either.
#[test]
fn protect_fails_again_until_the_root_is_written() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let oh = commit_with_refs(&shared, "x", &[]);
    let user = Store::open(shared.root(), None).unwrap();
    // Something in the way of the file the roots are written to, in each lease's directory.
    let ways: Vec<_> = fs::read_dir(shared.root().join("tmp"))
        .unwrap()
        .map(|e| e.unwrap().path().join("roots"))
        .filter(|p| !p.exists())
        .collect();
    for w in &ways {
        fs::create_dir(w).unwrap();
    }
    assert!(user.protect([oh]).is_err());
    assert!(user.protect([oh]).is_err(), "it is still not protected");
    for w in &ways {
        fs::remove_dir(w).unwrap();
    }
    user.protect([oh]).unwrap();
    let r = shared.gc(&GcOptions::default()).unwrap();
    assert!(r.deleted.is_empty(), "{:?}", r.deleted);
}

/// D-51: a partial download is one process's at a time, also for one that waited while the last
/// one finished, and removed the lock file.
#[test]
fn a_partial_waited_for_is_locked() {
    use std::sync::mpsc;
    use std::time::Duration;
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let oh = Oh::new(Digest::of(b"x"));
    let first = s.partial(&oh).unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let (s, oh) = (&s, &oh);
        let waits = |tx: mpsc::Sender<Partial>| {
            scope.spawn(move || {
                let _ = tx.send(s.partial(oh).unwrap());
            });
        };
        waits(tx.clone());
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "the second waits for the first"
        );
        first.finish();
        let second = rx.recv().unwrap();
        waits(tx.clone());
        let third = rx.recv_timeout(Duration::from_millis(300));
        assert!(third.is_err(), "two have the same partial at once");
        drop(second);
        rx.recv().unwrap();
    });
}

/// D-51: what a download still runs for stays; the rest goes.
#[test]
fn partials_in_use_are_not_cleared() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let [used, left] =
        ["used", "left"].map(|x| s.partial(&Oh::new(Digest::of(x.as_bytes()))).unwrap());
    for p in [&used, &left] {
        fs::write(p.payload(), "half").unwrap();
    }
    let gone = left.payload().to_owned();
    drop(left);
    assert_eq!(s.clear_partials().unwrap(), 1);
    assert!(!gone.exists());
    assert_eq!(fs::read(used.payload()).unwrap(), b"half");
    let kept = used.payload().to_owned();
    drop(used);
    assert_eq!(s.clear_partials().unwrap(), 1);
    assert!(!kept.exists());
}

/// D-62: what changed in referenced data, with the sizes before and after.
#[test]
fn a_changed_reference_says_how_sizes_changed() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let data = tmp.path().join("data");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("same"), "abc").unwrap();
    fs::write(data.join("grown"), "abc").unwrap();
    let (oh, _) = s.reference(&data, None, None).unwrap().unwrap();
    fs::write(data.join("same"), "xyz").unwrap();
    fs::write(data.join("grown"), "x".repeat(2048)).unwrap();
    let details = s
        .reference(&data, None, Some(&oh))
        .unwrap()
        .unwrap_err()
        .details();
    let line = |name: &str| details.iter().find(|l| l.contains(name)).unwrap();
    assert!(
        line("same").contains("3 B, same size, modified "),
        "{details:?}"
    );
    assert!(
        line("grown").contains("3 B → 2.0 KiB, modified "),
        "{details:?}"
    );
}

/// D-41: a GC that finds another one running leaves it, and its lock, alone.
#[test]
fn a_second_gc_is_refused_while_one_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let c = s
        .commit(&stage_dir(&s, "unused"), &ScanSpec::default())
        .unwrap();
    let lock = s.root().join(xin_store::gc::GC_LOCK);
    // Of a host we can't ask.
    fs::write(&lock, "{}").unwrap();
    let e = s.gc(&GcOptions::default()).unwrap_err().to_string();
    assert!(
        e.starts_with("another garbage collection is running (") && e.contains("gc.lock"),
        "{e}"
    );
    assert_eq!(fs::read(&lock).unwrap(), b"{}");
    assert!(s.has_object(&c.oh));
    fs::remove_file(&lock).unwrap();

    let dry = s
        .gc(&GcOptions {
            dry_run: true,
            ..Default::default()
        })
        .unwrap();
    assert!(s.has_object(&c.oh));
    let r = s.gc(&GcOptions::default()).unwrap();
    assert!(!lock.exists());
    assert_eq!(r.deleted.len(), 1);
    assert!(r.freed_bytes() > 1);
    assert_eq!(
        (r.freed_bytes(), &r.deleted),
        (r.deleted[0].1, &dry.deleted)
    );
}

/// D-42: a project root is stale once it wasn't refreshed for `stale_days`.
#[test]
fn project_roots_go_stale_after_the_days_given() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let root = |n: u8, days: i64| ProjectRoot {
        project: format!("{n}{n}{n}{n}{n}{n}{n}{n}-1111-4111-8111-111111111111"),
        path: b"/p".to_vec(),
        host: "elsewhere".into(),
        uid: 1,
        updated: (jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * days)).as_second(),
        objects: Default::default(),
    };
    for (n, days) in [(1, 0), (2, 3), (3, 6)] {
        shared.set_project_root(&root(n, days)).unwrap();
    }
    let stale = |stale_days| {
        let r = shared
            .gc(&GcOptions {
                stale_days,
                ..Default::default()
            })
            .unwrap();
        let mut stale: Vec<_> = r
            .project_roots
            .iter()
            .filter(|r| r.stale)
            .map(|r| r.root.project[..1].to_owned())
            .collect();
        stale.sort();
        stale
    };
    assert_eq!(stale(5), ["3"]);
    assert_eq!(stale(2), ["2", "3"]);
    assert_eq!(stale(30), [""; 0]);
}

/// Shared stores (D-42): a GC by a user whose umask or rights hide its lock from us is a
/// running GC, not a dead one whose lock may be taken.
#[test]
fn a_gc_lock_that_cannot_be_read_is_held() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let lock = s.root().join(xin_store::gc::GC_LOCK);
    fs::write(&lock, "{}").unwrap();
    fs::set_permissions(&lock, Permissions::from_mode(0o000)).unwrap();
    let e = s.gc(&GcOptions::default()).unwrap_err().to_string();
    assert!(
        e.starts_with("another garbage collection is running ("),
        "{e}"
    );
    assert!(lock.exists());
}

/// Shared stores (D-42): the other users can read our lock, whatever our umask, so they see
/// when we died.
#[test]
fn a_gc_lock_has_the_stores_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let world = InitOptions {
        read: ReadPolicy::World,
        ..Default::default()
    };
    for (dir, opts) in [("group", InitOptions::default()), ("world", world)] {
        let s = Store::init(&tmp.path().join(dir), opts).unwrap();
        let _lock = s.lock_exclusive().unwrap();
        assert_eq!(
            mode(&s.root().join(xin_store::gc::GC_LOCK)),
            s.header().read.file_mode(),
            "{dir}"
        );
    }
}

/// D-105: what a bookmark names stays, so a bookmark that can't be read stops a prune.
#[test]
fn a_prune_stops_at_a_bookmark_it_cannot_read() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let snaps: Vec<Snap> = (1..=2)
        .map(|n| {
            let snap = s
                .put_snapshot(&Value::object([("v", Value::Int(1)), ("n", Value::Int(n))]))
                .unwrap();
            s.put_snapshot_result(&snap, &Value::object([("jobs", Value::object::<&str>([]))]))
                .unwrap();
            s.advance_head(&snap).unwrap();
            snap
        })
        .collect();
    s.set_bookmark("paper", &snaps[0]).unwrap();
    let all_but_head = store_prune(jiff::Timestamp::now().as_millisecond() + 60_000);

    let file = s.root().join("refs/bookmarks/paper");
    fs::write(&file, "snap_").unwrap();
    let e = s.prune_history(&all_but_head).unwrap_err().to_string();
    assert!(e.contains("refs/bookmarks/paper"), "{e}");
    fs::set_permissions(&file, Permissions::from_mode(0o000)).unwrap();
    let e = s.prune_history(&all_but_head).unwrap_err().to_string();
    assert!(e.contains("refs/bookmarks/paper"), "{e}");
    assert!(s.snapshot(&snaps[0]).is_ok());

    // Not a bookmark: what a write that was interrupted left.
    fs::write(s.root().join("refs/bookmarks/.paper.tmp"), "").unwrap();
    s.set_bookmark("paper", &snaps[0]).unwrap();
    assert!(s.prune_history(&all_but_head).unwrap().pruned.is_empty());
    s.delete_bookmark("paper").unwrap();
    assert_eq!(s.prune_history(&all_but_head).unwrap().pruned.len(), 1);
    assert!(s.snapshot(&snaps[0]).is_err());
}

/// Prune all snapshots made before `before_ms`.
fn store_prune(before_ms: i64) -> PruneOptions {
    PruneOptions {
        policy: Policy {
            before_ms: Some(before_ms),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Refs, histories and records that can't be read are errors: taken for missing, a GC or
/// prune would remove what they name.
#[test]
fn what_cannot_be_read_is_not_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let new = |name: &str| {
        let s = Store::init(&tmp.path().join(name), InitOptions::default()).unwrap();
        let snap = s
            .put_snapshot(&Value::object([("v", Value::Int(1))]))
            .unwrap();
        (s, snap)
    };
    let failed = |r: Result<(), Report<StoreError>>, file: &str| {
        let e = r.expect_err(file).to_string();
        assert!(e.contains(file), "{file}: {e}");
    };

    // Not there: nothing.
    let (s, snap) = new("empty");
    for dir in ["refs/bookmarks", "refs/history", "refs/worktrees"] {
        let dir = s.root().join(dir);
        if dir.exists() {
            fs::remove_dir(dir).unwrap();
        }
    }
    assert_eq!(s.head().unwrap(), None);
    assert!(s.history().unwrap().is_empty());
    assert!(s.prune_markers().unwrap().is_empty());
    assert!(s.worktrees().unwrap().is_empty());
    assert!(s.bookmarks().unwrap().is_empty());
    assert_eq!(s.bookmark("a").unwrap(), None);
    assert_eq!(s.bookmark_time_ms("a").unwrap(), None);
    assert!(!s.delete_bookmark("a").unwrap());
    assert!(s.check_sessions().unwrap().is_empty());
    assert_eq!(s.snapshot_result(&snap).unwrap(), None);
    assert_eq!(s.snapshot_journal_entries(&snap).unwrap(), None);

    // A file where a directory belongs.
    let (s, _) = new("files");
    for dir in [
        "refs/bookmarks",
        "refs/history",
        "refs/worktrees",
        "refs/checks",
    ] {
        let dir = s.root().join(dir);
        if dir.exists() {
            fs::remove_dir(&dir).unwrap();
        }
        fs::write(&dir, "").unwrap();
    }
    failed(s.history().map(drop), "refs/history");
    failed(s.prune_markers().map(drop), "refs/history");
    failed(s.worktrees().map(drop), "refs/worktrees");
    failed(s.bookmarks().map(drop), "refs/bookmarks");
    failed(s.bookmark("a").map(drop), "refs/bookmarks/a");
    failed(s.bookmark_time_ms("a").map(drop), "refs/bookmarks/a");
    failed(s.delete_bookmark("a").map(drop), "refs/bookmarks/a");
    failed(s.check_sessions().map(drop), "refs/checks");

    // A directory where a file belongs.
    let (s, snap) = new("dirs");
    let record = s.root().join("s").join(snap.digest.sharded_path());
    fs::create_dir(record.with_extension("result.json")).unwrap();
    failed(s.snapshot_result(&snap).map(drop), ".result.json");
    fs::remove_dir(record.with_extension("result.json")).unwrap();
    fs::create_dir(record.with_extension("journal")).unwrap();
    failed(s.snapshot_journal_entries(&snap).map(drop), ".journal");
    let result = Value::object([("jobs", Value::object::<&str>([]))]);
    failed(s.put_snapshot_result(&snap, &result), ".journal");
    fs::create_dir(s.root().join("refs/HEAD")).unwrap();
    failed(s.head().map(drop), "refs/HEAD");
}

#[test]
fn bookmarks_have_a_time_and_plain_names() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let snap = s
        .put_snapshot(&Value::object([("v", Value::Int(1))]))
        .unwrap();
    s.set_bookmark("a.b_c+d-1", &snap).unwrap();
    let file = fs::File::options()
        .write(true)
        .open(s.root().join("refs/bookmarks/a.b_c+d-1"))
        .unwrap();
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_796_396_803_250);
    file.file().set_modified(t).unwrap();
    assert_eq!(
        s.bookmark_time_ms("a.b_c+d-1").unwrap(),
        Some(1_796_396_803_250)
    );
    for bad in ["", ".hidden", "a b", "a/b", "ä"] {
        let e = s.set_bookmark(bad, &snap).unwrap_err().to_string();
        assert!(e.starts_with("invalid bookmark name"), "{bad}: {e}");
    }
}

/// D-93: the sessions in the order they were started, whatever else is in the directory.
#[test]
fn check_sessions_are_read_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let rec = |n: i64| Value::object([("n", Value::Int(n))]);
    s.write_check_session(20, "late", &rec(2)).unwrap();
    s.write_check_session(3, "early-one", &rec(0)).unwrap();
    s.write_check_session(3, "early-one", &rec(1)).unwrap();
    let dir = s.root().join("refs/checks");
    fs::write(dir.join(".000000000000004-x.json"), "{").unwrap();
    fs::write(dir.join("000000000000004-x.json.orig"), "{").unwrap();
    assert_eq!(
        s.check_sessions().unwrap(),
        [
            ("early-one".to_owned(), rec(1)),
            ("late".to_owned(), rec(2))
        ]
    );
}

/// D-68: a clone that was moved says so when it is built again.
#[test]
fn a_moved_clone_records_where_it_is() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::init(&tmp.path().join("p/.xin/store"), InitOptions::default()).unwrap();
    let id = s.new_worktree(Path::new("/old")).unwrap();
    let clone = tmp.path().join("c/.xin");
    fs::create_dir_all(&clone).unwrap();
    symlink("../../p/.xin/store", clone.join("store")).unwrap();
    fs::write(clone.join("worktree"), &id).unwrap();
    Store::open(&clone.join("store"), None)
        .unwrap()
        .refresh_worktree_root(Path::new("/new"))
        .unwrap();
    let root = Some("/new".into());
    let clones = vec![Worktree { id, root }];
    assert_eq!(s.worktrees().unwrap(), clones);
    // The project itself is no clone.
    s.refresh_worktree_root(Path::new("/p")).unwrap();
    assert_eq!(s.worktrees().unwrap(), clones);
}

/// A store whose HEAD has a job that reads `input` and a `nix` job with `tool`: an import
/// that is copied, as is the `lib` it refers to, and has `source` archived with it.
struct NixSnapshot {
    s: Store,
    ih: Ih,
    /// The path and its copy.
    tool: (NixPath, Oh),
    lib: (NixPath, Oh),
    source: (NixPath, Oh),
    input: Oh,
}

fn nix_path(name: &str) -> NixPath {
    NixPath::new(&format!(
        "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-{name}"
    ))
    .unwrap()
}

/// Import a path as a copy, with a Nix root as well.
fn import_copied(s: &Store, name: &str, refs: Vec<NixPath>) -> (NixPath, Oh) {
    let path = nix_path(name);
    let copy = s
        .commit(&stage_dir(s, name), &ScanSpec::default())
        .unwrap()
        .oh;
    s.put_nix_import(&NixImport {
        path: path.clone(),
        nar_hash: "sha256-x".into(),
        nar_size: 1,
        refs,
        sigs: vec![],
        mode: ImportMode::Copied(copy),
    })
    .unwrap();
    let link = s.nix_root_link(&path).unwrap();
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(path.as_path(), link).unwrap();
    (path, copy)
}

fn nix_snapshot(dir: &Path) -> NixSnapshot {
    let s = new_store(dir);
    let lib = import_copied(&s, "lib", vec![]);
    let source = import_copied(&s, "source", vec![]);
    let tool = import_copied(&s, "tool", vec![lib.0.clone()]);
    s.put_nix_archive(&NixArchive {
        path: tool.0.clone(),
        drv: None,
        sources: Default::default(),
        source_info: Default::default(),
        paths: vec![source.0.clone()],
        at_ms: 0,
        log: None,
    })
    .unwrap();
    let input = s
        .commit(&stage_dir(&s, "input"), &ScanSpec::default())
        .unwrap()
        .oh;
    let ih = s
        .put_recipe(&Value::object([
            ("v", Value::Int(1)),
            ("inputs", Value::object([("in", Value::id(input))])),
        ]))
        .unwrap();
    let snap = s
        .put_snapshot(&Value::object([("v", Value::Int(1))]))
        .unwrap();
    let jobs = Value::object([
        ("a", Value::object([("ih", Value::id(ih))])),
        (
            "tool",
            Value::object([("nix_path", Value::str(tool.0.as_str()))]),
        ),
    ]);
    s.put_snapshot_result(&snap, &Value::object([("jobs", jobs)]))
        .unwrap();
    s.advance_head(&snap).unwrap();
    NixSnapshot {
        s,
        ih,
        tool,
        lib,
        source,
        input,
    }
}

/// D-14, D-106: a snapshot's Nix paths, what they refer to and what was archived for them
/// stay, with their roots; so does the root of a path that depends on one of them.
#[test]
fn gc_keeps_the_nix_paths_of_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let NixSnapshot {
        s,
        tool,
        lib,
        source,
        input,
        ..
    } = nix_snapshot(tmp.path());
    let user = import_copied(&s, "user", vec![lib.0.clone()]);
    let unused = import_copied(&s, "unused", vec![]);
    let r = s.gc(&GcOptions::default()).unwrap();
    assert_eq!(r.nix_released, [unused.0.basename()]);
    let roots: Vec<_> = s
        .nix_root_links()
        .unwrap()
        .into_iter()
        .map(|(_, p)| p)
        .collect();
    assert_eq!(
        roots,
        [&lib.0, &source.0, &tool.0, &user.0].map(NixPath::clone)
    );
    let mut deleted: Vec<Oh> = r.deleted.iter().map(|(oh, _)| *oh).collect();
    deleted.sort();
    let mut expected = vec![unused.1, user.1];
    expected.sort();
    assert_eq!(deleted, expected);
    for oh in [tool.1, lib.1, source.1, input] {
        assert!(s.has_object(&oh));
    }
}

/// D-192: a copied Nix path is read again, not looked up; an archive is whole only with all of
/// its copies, which the records alone don't say.
#[test]
fn a_nix_archive_is_checked_against_its_copies() {
    let tmp = tempfile::tempdir().unwrap();
    let NixSnapshot {
        s,
        tool,
        lib,
        source,
        ..
    } = nix_snapshot(tmp.path());
    for (p, oh) in [&tool, &lib, &source] {
        let mut rec = s.nix_import(p).unwrap().unwrap();
        // Caches the hash of the undamaged copy, as archiving does.
        rec.nar_hash = s.object_nar_hash(oh).unwrap();
        s.put_nix_import(&rec).unwrap();
        assert_eq!(s.check_nix_copy(p).unwrap(), None);
    }
    let a = s.nix_archive(&tool.0).unwrap().unwrap();
    let all = [&tool.0, &lib.0, &source.0].map(Clone::clone);
    assert_eq!(s.nix_archive_closure(&a).unwrap(), all.into());
    assert!(s.nix_archived(&tool.0).unwrap());
    assert!(!s.nix_archived(&lib.0).unwrap(), "copied, not archived");

    // Damaged: its size and records are as before, and so is the cached hash.
    let file = s.object_path(&lib.1).join("data.tsv");
    fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
    fs::write(&file, "bil").unwrap();
    let want = s.nix_import(&lib.0).unwrap().unwrap().nar_hash;
    match s.check_nix_copy(&lib.0).unwrap() {
        Some(NixFault::Damaged { want: w, got }) => assert!(w == want && got != want),
        f => panic!("{f:?}"),
    }

    // Gone, with its record left: the archive isn't whole any more.
    fs::remove_file(s.manifest_path(&source.1)).unwrap();
    assert_eq!(
        s.check_nix_copy(&source.0).unwrap(),
        Some(NixFault::Missing(source.1))
    );
    assert!(!s.nix_archived(&tool.0).unwrap());

    let mut rec = s.nix_import(&source.0).unwrap().unwrap();
    rec.mode = ImportMode::Rooted;
    s.put_nix_import(&rec).unwrap();
    assert_eq!(s.check_nix_copy(&source.0).unwrap(), Some(NixFault::Rooted));
    fs::remove_file(s.nix_record_path(&source.0)).unwrap();
    assert_eq!(
        s.check_nix_copy(&source.0).unwrap(),
        Some(NixFault::NotImported)
    );
    // Still part of the archive.
    assert!(s.nix_archive_closure(&a).unwrap().contains(&source.0));
}

/// A record that can't be read says nothing of what it keeps, so a GC stops at it: the
/// objects it names may be nowhere else.
#[test]
fn gc_stops_at_a_record_it_cannot_read() {
    let tmp = tempfile::tempdir().unwrap();
    let NixSnapshot {
        s,
        ih,
        tool,
        lib,
        source,
        input,
    } = nix_snapshot(tmp.path());
    // Its source changed since: only an ingest record says that this may be the only copy.
    let data = tmp.path().join("raw.txt");
    fs::write(&data, "raw data").unwrap();
    let (ingested, _) = s.ingest(&data).unwrap();
    fs::write(&data, "edited").unwrap();
    let ingest_record = fs::read_dir(s.root().join("p").join(ingested.digest.sharded_path()))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    for file in [
        s.nix_record_path(&tool.0),
        s.nix_archive_path(&tool.0),
        s.recipe_path(&ih),
        ingest_record,
    ] {
        let good = fs::read(&file).unwrap();
        fs::remove_file(&file).unwrap();
        fs::write(&file, &good[..good.len() / 2]).unwrap();
        let e = s.gc(&GcOptions::default()).unwrap_err().to_string();
        assert!(e.contains(file.to_str().unwrap()), "{e}");
        fs::remove_file(&file).unwrap();
        fs::write(&file, good).unwrap();
    }
    assert!(s.gc(&GcOptions::default()).unwrap().deleted.is_empty());
    for oh in [tool.1, lib.1, source.1, input, ingested] {
        assert!(s.has_object(&oh));
    }
}

/// D-105: a prune takes the snapshots outside the window, the jobs only they had, and the
/// failed runs of jobs that worked later, each with its logs; the history says what is gone.
#[test]
fn a_prune_removes_what_only_pruned_snapshots_had() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let recipe = |n: i64| {
        s.put_recipe(&Value::object([("v", Value::Int(n))]))
            .unwrap()
    };
    let (kept_job, old_job) = (recipe(1), recipe(2));
    let run = |ih: &Ih, status: &str, start_ms: i64| {
        let log = s.put_log(format!("{ih} {start_ms}").as_bytes()).unwrap();
        let rel = s
            .put_exec_record(
                ih,
                &Value::object([
                    (
                        "job_id",
                        Value::str(if *ih == kept_job { "a" } else { "b" }),
                    ),
                    ("status", Value::str(status)),
                    ("start_ms", Value::Int(start_ms)),
                    ("log", Value::id(log)),
                ]),
            )
            .unwrap();
        (s.root().join(rel), s.log_path(&log))
    };
    let failed_before = run(&kept_job, "failed", 10);
    let kept_runs = [
        run(&kept_job, "mismatch", 5),
        run(&kept_job, "ok", 20),
        run(&kept_job, "failed", 20),
        run(&kept_job, "failed", 30),
    ];
    let old_runs = [run(&old_job, "ok", 1), run(&old_job, "failed", 2)];
    s.keep_failed(s.stage().unwrap(), &old_job, "1-x", "out")
        .unwrap();
    s.keep_failed(s.stage().unwrap(), &kept_job, "1-x", "out")
        .unwrap();
    let snaps: Vec<Snap> = [old_job, old_job, kept_job]
        .iter()
        .enumerate()
        .map(|(n, ih)| {
            let n = Value::Int(n as i64);
            let snap = s
                .put_snapshot(&Value::object([("v", Value::Int(1)), ("n", n)]))
                .unwrap();
            let job = Value::object([("ih", Value::id(*ih))]);
            s.put_snapshot_result(
                &snap,
                &Value::object([("jobs", Value::object([("j", job)]))]),
            )
            .unwrap();
            advance(&s, &snap);
            snap
        })
        .collect();
    // Nothing names it, but it is here: a GC's to remove, not a prune's.
    let loose = s
        .commit(&stage_dir(&s, "loose"), &ScanSpec::default())
        .unwrap()
        .oh;
    let history = s.history().unwrap();
    let opts = store_prune(jiff::Timestamp::now().as_millisecond() + 60_000);

    // Needs the store to itself, and says why it can't have it.
    let other = Store::open(s.root(), None).unwrap();
    let e = s.prune_history(&opts).unwrap_err().to_string();
    assert!(
        e.starts_with("the store is in use by 1 other process(es): prune it"),
        "{e}"
    );
    drop(other);

    let dry = s
        .prune_history(&PruneOptions {
            dry_run: true,
            ..opts.clone()
        })
        .unwrap();
    assert_eq!(s.history().unwrap(), history);
    assert!(s.prune_markers().unwrap().is_empty());
    let r = s.prune_history(&opts).unwrap();
    assert_eq!(format!("{dry:?}"), format!("{r:?}"));
    assert_eq!(
        (r.snapshots, r.recipes, r.records, r.failed_records),
        (3, 1, 3, 1)
    );
    assert_eq!((r.logs, r.attempts, r.manifests), (3, 1, 0));
    assert!(r.log_bytes > 3);
    assert_eq!(
        r.pruned,
        [
            (history[0].time_ms, snaps[0]),
            (history[1].time_ms, snaps[1])
        ]
    );

    assert!(s.manifest(&loose).is_ok());
    assert_eq!(s.history().unwrap(), history[2..]);
    assert!(s.snapshot(&snaps[0]).is_err() && s.snapshot(&snaps[2]).is_ok());
    assert!(s.recipe(&old_job).unwrap().is_none() && s.recipe(&kept_job).unwrap().is_some());
    for (record, log) in old_runs.iter().chain([&failed_before]) {
        assert!(!record.exists() && !log.exists(), "{record:?}");
    }
    for (record, log) in &kept_runs {
        assert!(record.exists() && log.exists(), "{record:?}");
    }
    let left: Vec<Ih> = s
        .list_failed()
        .unwrap()
        .into_iter()
        .map(|(ih, ..)| ih)
        .collect();
    assert_eq!(left, [kept_job]);

    let markers = s.prune_markers().unwrap();
    assert_eq!(markers.len(), 1);
    assert_eq!(
        (markers[0].first_ms, markers[0].last_ms, markers[0].count),
        (history[0].time_ms, history[1].time_ms, 2)
    );
    // Only the markers: what an interrupted write or an editor left is not one.
    let dir = s.root().join("refs/history");
    for name in ["1-pruned-x.json.orig", "x.json"] {
        fs::write(dir.join(name), markers_file(&dir)).unwrap();
    }
    assert_eq!(s.prune_markers().unwrap(), markers);
}

/// The contents of a history's only prune marker.
fn markers_file(history: &Path) -> Vec<u8> {
    let marker = fs::read_dir(history)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            let name = p.file_name().unwrap().to_str().unwrap();
            name.contains("-pruned-") && name.ends_with(".json")
        });
    fs::read(marker.unwrap()).unwrap()
}

#[test]
fn a_prune_says_what_it_could_not_read_or_remove() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let log = s.log_path(&s.put_log(b"of nothing").unwrap());
    let shard = log.parent().unwrap();
    fs::set_permissions(shard, Permissions::from_mode(0o500)).unwrap();
    let e = s.prune_history(&store_prune(0)).unwrap_err().to_string();
    assert!(e.contains(log.to_str().unwrap()), "{e}");
    fs::set_permissions(shard, Permissions::from_mode(0o700)).unwrap();
    assert_eq!(s.prune_history(&store_prune(0)).unwrap().logs, 1);
    assert!(!log.exists());

    // No log was ever written; something else is there.
    let logs = s.root().join("l");
    fs::remove_dir_all(&logs).unwrap();
    assert_eq!(s.prune_history(&store_prune(0)).unwrap().logs, 0);
    fs::write(&logs, "").unwrap();
    let e = s.prune_history(&store_prune(0)).unwrap_err().to_string();
    assert!(e.contains(logs.to_str().unwrap()), "{e}");
}

/// D-100: what comes along for a job of a clone, taken from any of the stores given.
#[test]
fn a_pruned_clone_takes_what_its_jobs_need() {
    let tmp = tempfile::tempdir().unwrap();
    let NixSnapshot {
        s,
        ih,
        tool,
        lib,
        source,
        input,
    } = nix_snapshot(tmp.path());
    // The output of `a`, which another job made as well.
    let made = s
        .commit(&stage_dir(&s, "made"), &ScanSpec::default())
        .unwrap()
        .oh;
    let other = s
        .put_recipe(&Value::object([("kind", Value::str("build"))]))
        .unwrap();
    let outputs: BTreeMap<String, Oh> = [("out".to_owned(), made)].into();
    s.claim(&other, &outputs, None).unwrap();
    let log = s.put_log(b"hello").unwrap();
    let exec = s
        .put_exec_record(
            &ih,
            &Value::object([("logs", Value::object([("stdout", Value::id(log))]))]),
        )
        .unwrap();
    s.claim(&ih, &outputs, Some(&exec)).unwrap();
    let snap = s
        .put_snapshot(&Value::object([
            ("v", Value::Int(1)),
            ("time_ms", Value::Int(77)),
        ]))
        .unwrap();
    let jobs = Value::object([
        (
            "a",
            Value::object([
                ("ih", Value::id(ih)),
                ("state", Value::str("built")),
                ("outputs", Value::object([("out", Value::id(made))])),
            ]),
        ),
        (
            "tool",
            Value::object([
                ("nix_path", Value::str(tool.0.as_str())),
                ("state", Value::str("resolved")),
            ]),
        ),
        (
            "b",
            Value::object([
                ("ih", Value::id(other)),
                ("state", Value::str("built")),
                ("outputs", Value::object([("out", Value::id(made))])),
            ]),
        ),
        ("bad", Value::object([("state", Value::str("failed"))])),
    ]);
    s.put_snapshot_result(&snap, &Value::object([("jobs", jobs)]))
        .unwrap();
    let clone = |name: &str, jobs: &[&str], from: &Store, others: &[&Store]| {
        from.pruned_clone(
            &tmp.path().join(name),
            &snap,
            &["a".to_owned()],
            &jobs.iter().map(|j| (*j).to_owned()).collect(),
            others,
            false,
            &Default::default(),
        )
    };
    let e = clone("bad", &["a", "bad", "none"], &s, &[]).unwrap_err();
    assert!(
        e.to_string()
            .ends_with("for 2 job(s) the clone needs: bad (failed), none (not in this build)"),
        "{e}"
    );

    // Not in a history (it was pruned from it): the snapshot's own time.
    let p = clone("c1", &["a", "tool"], &s, &[]).unwrap();
    let c = Store::open(&tmp.path().join("c1"), None).unwrap();
    assert_eq!(c.history().unwrap()[0].time_ms, 77);
    assert_eq!((p.jobs, p.jobs_before), (2, 4));
    assert_eq!((p.nix, p.nix_copied, p.nix_roots), (3, 3, 0));
    assert_eq!((p.objects, p.exec_records), (5, 1));
    let size = |oh: &Oh| match s.manifest(oh).unwrap()["size"] {
        Value::Int(n) => n as u64,
        _ => panic!(),
    };
    let objects = [made, input, tool.1, lib.1, source.1];
    assert_eq!(p.bytes, objects.iter().map(size).sum::<u64>());
    for oh in &objects {
        assert!(c.has_object(oh));
    }
    assert_eq!(c.nix_archive(&tool.0).unwrap().unwrap().paths, [source.0]);
    assert_eq!(c.read_log_bytes(&log).unwrap(), b"hello");
    assert_eq!(c.exec_records(&ih).unwrap().len(), 1);
    assert_eq!(c.producers(&made).unwrap(), [Producer::Job(ih)]);

    // Left out: what it was, but not the object.
    let p = s
        .pruned_clone(
            &tmp.path().join("described"),
            &snap,
            &["b".to_owned()],
            &["b".to_owned()].into(),
            &[],
            false,
            &["build"].into(),
        )
        .unwrap();
    let described = Store::open(&tmp.path().join("described"), None).unwrap();
    assert_eq!((p.objects, p.left_out), (0, 1));
    assert_eq!((p.bytes, p.left_out_bytes), (0, size(&made)));
    assert!(!described.has_object(&made));
    assert_eq!(
        described.manifest(&made).unwrap(),
        s.manifest(&made).unwrap()
    );

    // In a history: when that says.
    advance(&s, &snap);
    clone("c2", &["a"], &s, &[]).unwrap();
    let c = Store::open(&tmp.path().join("c2"), None).unwrap();
    assert_eq!(
        c.history().unwrap()[0].time_ms,
        s.history().unwrap().last().unwrap().time_ms
    );

    // The record of the run is gone, or what is named isn't one: the clone does without.
    fs::remove_file(s.root().join(&exec)).unwrap();
    fs::write(tmp.path().join("private.json"), "{}").unwrap();
    for (dest, exec) in [
        ("gone", &*exec),
        ("outside", "x/../../private.json"),
        ("header", "xin-store.json"),
    ] {
        let claim = format!("r/{}.json", ih.digest.sharded_path());
        fs::remove_file(s.root().join(claim)).unwrap();
        s.claim(&ih, &outputs, Some(exec)).unwrap();
        assert_eq!(clone(dest, &["a"], &s, &[]).unwrap().exec_records, 0);
    }

    // Not what can't be read.
    let alt = s.root().join(format!("r/{}.alt", ih.digest.sharded_path()));
    fs::write(&alt, "").unwrap();
    let e = clone("alt", &["a"], &s, &[]).unwrap_err().to_string();
    assert!(e.contains(alt.to_str().unwrap()), "{e}");
    fs::remove_file(&alt).unwrap();

    // What this store lacks comes from the others; what none has is an error.
    let empty = Store::init(&tmp.path().join("empty"), InitOptions::default()).unwrap();
    for file in ["json", "result.json"] {
        let rel = Path::new("s")
            .join(snap.digest.sharded_path())
            .with_extension(file);
        fs::create_dir_all(empty.root().join(&rel).parent().unwrap()).unwrap();
        fs::copy(s.root().join(&rel), empty.root().join(&rel)).unwrap();
    }
    assert_eq!(
        clone("c3", &["a", "tool"], &empty, &[&s]).unwrap().objects,
        5
    );
    let p = empty
        .pruned_clone(
            &tmp.path().join("described-again"),
            &snap,
            &["b".to_owned()],
            &["b".to_owned()].into(),
            &[&described],
            false,
            &["build"].into(),
        )
        .unwrap();
    assert_eq!((p.objects, p.left_out), (0, 1));
    fs::remove_file(s.nix_record_path(&lib.0)).unwrap();
    let e = clone("c4", &["a", "tool"], &empty, &[&s]).unwrap_err();
    assert!(
        matches!(e.current_context(), StoreError::NixNotImported(p) if *p == lib.0),
        "{e}"
    );
    assert!(!tmp.path().join("c4").exists());
}

/// D-79: a directory in `failed/` that doesn't say whose it is (its `ih` file is lost) is
/// nobody's: the IH gets another.
#[test]
fn a_failed_dir_without_its_ih_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let ih = Ih::parse(&format!("ih_a7a8fc3012{}", "0".repeat(54))).unwrap();
    let lost = s.root().join("failed/a7a8fc30/1-x");
    fs::create_dir_all(&lost).unwrap();
    let stage = s.stage().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    // In a thread: it went on forever.
    std::thread::spawn(move || tx.send(s.keep_failed(stage, &ih, "2-y", "out")));
    let kept = rx.recv_timeout(std::time::Duration::from_secs(10));
    assert_eq!(kept.expect("it ends").unwrap(), "failed/a7a8fc301/2-y");
    assert!(lost.exists());
}

/// Processes that keep a failure of one recipe at the same time agree on its directory.
#[test]
fn concurrent_failures_of_a_recipe_share_a_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let root = new_store(tmp.path()).root().to_owned();
    let start = std::sync::Barrier::new(8);
    // Judged at the end: a thread that panicked would leave the others at the barrier.
    let kept: Vec<(String, String)> = std::thread::scope(|t| {
        let threads: Vec<_> = (0..8)
            .map(|n| {
                let (root, start) = (&root, &start);
                t.spawn(move || {
                    let s = Store::open(root, None).unwrap();
                    let keep = |i: u32| {
                        let ih = Ih::parse(&format!("ih_{i:08x}{}", "0".repeat(56))).unwrap();
                        let stage = s.stage().unwrap();
                        start.wait();
                        let kept = s.keep_failed(stage, &ih, &format!("{n}-x"), "out");
                        let kept = kept.unwrap_or_else(|e| e.to_string());
                        (kept, format!("failed/{i:08x}/{n}-x"))
                    };
                    (0..300).map(keep).collect::<Vec<_>>()
                })
            })
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect()
    });
    let wrong: Vec<_> = kept.iter().filter(|(got, want)| got != want).collect();
    assert!(wrong.is_empty(), "{} wrong: {:?}", wrong.len(), wrong[0]);
}

/// A failure that can't be kept is an error, not another try for ever: a directory that isn't
/// writable, and one in the way that has the whole hash for its name.
#[test]
fn a_failed_dir_that_cannot_be_made_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let ih = Ih::parse(&format!("ih_a7a8fc3012{}", "0".repeat(54))).unwrap();
    let keep = |s: Store| {
        let stage = s.stage().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(s.keep_failed(stage, &ih, "1-x", "out").is_err()));
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("it ends")
    };
    let s = new_store(tmp.path());
    let failed = s.root().join("failed");
    let taken = failed.join(ih.digest.to_hex());
    fs::create_dir_all(taken.join("1-x")).unwrap();
    assert!(keep(s));
    fs::remove_dir_all(&taken).unwrap();
    fs::set_permissions(&failed, Permissions::from_mode(0o555)).unwrap();
    let refused = keep(Store::open(&tmp.path().join("store"), None).unwrap());
    fs::set_permissions(&failed, Permissions::from_mode(0o755)).unwrap();
    assert!(refused);
}

/// D-152: a line of a project's journal that was cut short (a full disk, a crash) doesn't
/// take the next one with it: that object is glued, so it must stay.
#[test]
fn a_torn_journal_line_ends_there() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let project = Store::init(&tmp.path().join("p/.xin/store"), InitOptions::default()).unwrap();
    let object = |marker: &str| {
        shared
            .commit(&stage_dir(&shared, marker), &ScanSpec::default())
            .unwrap()
            .oh
    };
    let (a, b) = (object("a"), object("b"));
    assert!(project.glue_closure(&shared, &[a]).unwrap());
    let journal = shared
        .root()
        .join(format!("roots/{}.add", project.root_id()));
    let mut data = fs::read(&journal).unwrap();
    data.extend_from_slice(b"oh_0123");
    fs::write(&journal, data).unwrap();
    assert!(project.glue_closure(&shared, &[b]).unwrap());
    let roots = shared.project_roots().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].objects, [a, b].into());
}

/// D-42, D-152: what a GC reads of the projects and processes that use a shared store. It
/// must stop at what it can't read: those objects would go.
#[test]
fn roots_of_a_shared_store_are_read_or_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let s = shared_store(tmp.path());
    let roots = s.root().join("roots");
    let id = "11111111-1111-4111-8111-111111111111";
    let oh = s
        .commit(&stage_dir(&s, "a"), &ScanSpec::default())
        .unwrap()
        .oh;
    assert!(!s.remove_project_root(id).unwrap());
    let root = ProjectRoot {
        project: id.into(),
        path: b"/p".to_vec(),
        host: "h".into(),
        uid: 1,
        updated: 5,
        objects: [oh].into(),
    };
    s.set_project_root(&root).unwrap();

    // Not roots: hidden files, directories, other names.
    fs::write(roots.join(".22222222-1111.json"), "").unwrap();
    fs::create_dir(roots.join("33333333-1111.json")).unwrap();
    fs::write(roots.join("notes.json"), "").unwrap();
    assert_eq!(s.project_roots().unwrap(), slice(&root));

    // Without a root file, the journal alone counts; an empty one says nothing.
    let journal = roots.join(format!("{id}.add"));
    let file = roots.join(format!("{id}.json"));
    fs::remove_file(&file).unwrap();
    fs::write(&journal, "").unwrap();
    assert!(s.project_roots().unwrap().is_empty());
    fs::write(&journal, format!("{oh}\n")).unwrap();
    let from_journal = s.project_roots().unwrap();
    assert_eq!(from_journal.len(), 1);
    assert_eq!(
        (from_journal[0].uid, &from_journal[0].objects),
        (-1, &root.objects)
    );
    assert!(s.remove_project_root(id).unwrap());
    assert!(!journal.exists());

    // Who can't make or open the lock file reads without it.
    s.set_project_root(&root).unwrap();
    let lock = roots.join(format!("{id}.lock"));
    fs::set_permissions(&lock, Permissions::from_mode(0o000)).unwrap();
    assert_eq!(s.project_roots().unwrap(), slice(&root));
    // Any other error is one.
    fs::remove_file(&lock).unwrap();
    symlink("loop", roots.join("loop")).unwrap();
    symlink("loop", &lock).unwrap();
    let stops = |file: &Path| {
        let e = s.project_roots().unwrap_err().to_string();
        assert!(e.contains(file.to_str().unwrap()), "{e}");
        assert!(s.gc(&GcOptions::default()).is_err());
        assert!(s.has_object(&oh));
    };
    stops(&lock);
    fs::remove_file(&lock).unwrap();
    fs::remove_file(roots.join("loop")).unwrap();

    for file in [&journal, &file] {
        let _ = fs::remove_file(file);
        fs::create_dir(file).unwrap();
        if file == &journal {
            stops(file);
            let e = s.remove_project_root(id).unwrap_err().to_string();
            assert!(e.contains(file.to_str().unwrap()), "{e}");
        }
        fs::remove_dir(file).unwrap();
    }

    // The objects another process uses.
    let processes = || -> Vec<_> {
        fs::read_dir(s.root().join("tmp"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect()
    };
    let before = processes();
    let other = Store::open(s.root(), None).unwrap();
    other.protect([oh]).unwrap();
    assert!(s.gc(&GcOptions::default()).unwrap().deleted.is_empty());
    let temp = processes()
        .into_iter()
        .find(|p| !before.contains(p))
        .unwrap()
        .join("roots");
    fs::remove_file(&temp).unwrap();
    fs::create_dir(&temp).unwrap();
    let e = s.gc(&GcOptions::default()).unwrap_err().to_string();
    assert!(e.contains(temp.to_str().unwrap()), "{e}");
}

fn slice<T>(x: &T) -> &[T] {
    std::slice::from_ref(x)
}

/// D-152: a journal another user of the project made, which we can't write to, is replaced
/// by a copy with ours added.
#[test]
fn a_journal_we_cannot_write_to_is_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let project = Store::init(&tmp.path().join("p/.xin/store"), InitOptions::default()).unwrap();
    let object = |marker: &str| {
        shared
            .commit(&stage_dir(&shared, marker), &ScanSpec::default())
            .unwrap()
            .oh
    };
    let (a, b) = (object("a"), object("b"));
    assert!(project.glue_closure(&shared, &[a]).unwrap());
    let journal = shared
        .root()
        .join(format!("roots/{}.add", project.root_id()));
    assert_eq!(mode(&journal), 0o640);
    fs::set_permissions(&journal, Permissions::from_mode(0o440)).unwrap();
    assert!(project.glue_closure(&shared, &[b]).unwrap());
    assert_eq!(mode(&journal), 0o640);
    assert_eq!(shared.project_roots().unwrap()[0].objects, [a, b].into());
    // A directory can't be.
    let c = object("c");
    fs::remove_file(&journal).unwrap();
    fs::create_dir(&journal).unwrap();
    let e = project.glue_closure(&shared, &[c]).unwrap_err().to_string();
    assert!(e.contains(journal.to_str().unwrap()), "{e}");
    assert!(!project.is_glue(&c), "no stub without a root");
}

/// D-27, D-42: the directories of a shared store are the group's, new files' group too.
#[test]
fn directories_have_the_stores_mode() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, shared, read, expected) in [
        ("a", false, ReadPolicy::Group, 0o750),
        ("b", false, ReadPolicy::World, 0o755),
        ("c", true, ReadPolicy::Group, 0o2770),
        ("d", true, ReadPolicy::World, 0o2775),
    ] {
        let s = Store::init(&tmp.path().join(name), InitOptions { shared, read }).unwrap();
        let log = s.log_path(&s.put_log(b"x").unwrap());
        assert_eq!(mode(log.parent().unwrap()), expected, "{name}");
        assert_eq!(mode(&log), read.file_mode(), "{name}");
        // Version 4, variant 1.
        let id = s.header().store_id.as_bytes();
        assert_eq!((id.len(), id[14]), (36, b'4'));
        assert!(b"89ab".contains(&id[19]));
    }
}

/// D-4: every other result of a job is kept, and one that can't be read is an error.
#[test]
fn alternates_are_the_other_results() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let ih = s
        .put_recipe(&Value::object([("v", Value::Int(1))]))
        .unwrap();
    let outputs = |marker: &str| -> BTreeMap<String, Oh> {
        let c = s
            .commit(&stage_dir(&s, marker), &ScanSpec::default())
            .unwrap();
        [("out".to_owned(), c.oh)].into()
    };
    let (a, b, c) = (outputs("a"), outputs("b"), outputs("c"));
    assert!(s.alternates(&ih).unwrap().is_empty());
    s.claim(&ih, &a, None).unwrap();
    assert!(s.alternates(&ih).unwrap().is_empty());
    for other in [&b, &c, &b] {
        assert!(matches!(
            s.claim(&ih, other, None).unwrap(),
            ClaimOutcome::Conflict { canonical } if canonical == a
        ));
    }
    let r = s.lookup(&ih).unwrap().unwrap();
    assert!(r.conflicted && r.outputs == a);
    let base = s.root().join("r").join(ih.digest.sharded_path());
    fs::write(base.with_extension("alt").join("notes.txt"), "").unwrap();
    let mut alternates = s.alternates(&ih).unwrap();
    alternates.sort();
    let mut expected = vec![b, c];
    expected.sort();
    assert_eq!(alternates, expected);
    fs::write(base.with_extension("alt").join("x.json"), "{").unwrap();
    assert!(s.alternates(&ih).is_err());
}

/// D-190: another store's claim that differs from ours is a conflict, its objects not here.
#[test]
fn a_different_claim_elsewhere_is_a_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let ih = s
        .put_recipe(&Value::object([("v", Value::Int(1))]))
        .unwrap();
    let c = s
        .commit(&stage_dir(&s, "ours"), &ScanSpec::default())
        .unwrap();
    let ours: BTreeMap<String, Oh> = [("out".to_owned(), c.oh)].into();
    let theirs: BTreeMap<String, Oh> =
        [("out".to_owned(), Oh::new(Digest::of(b"never here")))].into();
    assert!(
        s.claimed_elsewhere(&ih, &theirs).is_err(),
        "no claim of ours"
    );
    s.claim(&ih, &ours, None).unwrap();
    s.claimed_elsewhere(&ih, &ours).unwrap();
    assert!(!s.lookup(&ih).unwrap().unwrap().conflicted, "the same");
    s.claimed_elsewhere(&ih, &theirs).unwrap();
    let r = s.lookup(&ih).unwrap().unwrap();
    assert!(r.conflicted && r.outputs == ours);
    assert_eq!(s.alternates(&ih).unwrap(), [theirs]);
}

/// D-62: one reference per content; it leads to the data last given, and an object that
/// stood for a reference goes with it.
#[test]
fn references_follow_their_data() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    assert!(s.references().unwrap().is_empty());
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    fs::write(&a, "data").unwrap();
    fs::write(&b, "data").unwrap();
    let (oh, _) = s.reference(&a, None, None).unwrap().unwrap();
    assert_eq!(s.reference(&b, None, None).unwrap().unwrap().0, oh);
    assert_eq!(s.reference_path(&oh).unwrap(), b);
    assert_eq!(s.references().unwrap(), [(oh, b.clone())].into());

    assert!(s.reference_changed(&oh).unwrap().is_none());
    fs::remove_file(&b).unwrap();
    let gone = s.reference_changed(&oh).unwrap().unwrap();
    assert_eq!(gone.describe(), "it is gone");
    // Not gone, but unreadable.
    fs::write(&b, "other").unwrap();
    fs::set_permissions(&b, Permissions::from_mode(0o000)).unwrap();
    let e = s.reference_changed(&oh).unwrap_err().to_string();
    assert!(e.contains(b.to_str().unwrap()), "{e}");

    // The record can't be removed: the object stays.
    let record = s
        .root()
        .join(format!("ext/{}.json", oh.digest.sharded_path()));
    let shard = record.parent().unwrap();
    fs::set_permissions(shard, Permissions::from_mode(0o500)).unwrap();
    let e = s.trash(&oh).unwrap_err().to_string();
    fs::set_permissions(shard, Permissions::from_mode(0o700)).unwrap();
    assert!(e.contains(record.to_str().unwrap()), "{e}");
    assert!(s.trash(&oh).unwrap() && !record.exists());

    fs::remove_dir_all(s.root().join("ext")).unwrap();
    fs::write(s.root().join("ext"), "").unwrap();
    let e = s.references().unwrap_err().to_string();
    assert!(e.contains("/ext"), "{e}");
}

/// Records and headers that can't be read are errors, not missing.
#[test]
fn unreadable_records_are_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let ih = s
        .put_recipe(&Value::object([("v", Value::Int(1))]))
        .unwrap();
    let nix = nix_path("x");
    assert_eq!(s.nix_import(&nix).unwrap(), None);
    s.remove_nix_root(&nix).unwrap();
    assert!(s.exec_records(&ih).unwrap().is_empty());
    let runs = s.root().join("x").join(ih.digest.sharded_path());
    let link = s.nix_root_link(&nix).unwrap();
    for dir in [&s.nix_record_path(&nix), &link, &s.recipe_path(&ih)] {
        let _ = fs::remove_file(dir);
        fs::create_dir_all(dir).unwrap();
    }
    fs::create_dir_all(runs.parent().unwrap()).unwrap();
    fs::write(&runs, "").unwrap();
    for (r, file) in [
        (s.nix_import(&nix).map(drop), s.nix_record_path(&nix)),
        (s.remove_nix_root(&nix), link),
        (s.recipe(&ih).map(drop), s.recipe_path(&ih)),
        (s.exec_records(&ih).map(drop), runs),
    ] {
        let e = r.unwrap_err().to_string();
        assert!(e.contains(file.to_str().unwrap()), "{e}");
    }

    let header = tmp.path().join("no/xin-store.json");
    fs::create_dir_all(&header).unwrap();
    let root = header.parent().unwrap();
    for e in [
        Store::open(root, None).map(drop),
        Store::open_unleased(root, None).map(drop),
        store::upgrade(root).map(drop),
    ] {
        let e = e.unwrap_err();
        assert!(!matches!(e.current_context(), StoreError::NotAStore(_)));
    }
    fs::remove_dir(&header).unwrap();
    for e in [
        Store::open(root, None).map(drop),
        Store::open_unleased(root, None).map(drop),
        store::upgrade(root).map(drop),
    ] {
        let e = e.unwrap_err();
        assert!(matches!(e.current_context(), StoreError::NotAStore(_)));
    }
}

/// D-148: in a shared store, only our own failures; they are ours here.
#[test]
fn our_failures_in_a_shared_store_are_ours_to_remove() {
    let tmp = tempfile::tempdir().unwrap();
    let s = shared_store(tmp.path());
    let ih = Ih::parse(&format!("ih_{}", "ab".repeat(32))).unwrap();
    s.keep_failed(s.stage().unwrap(), &ih, "1-x", "out")
        .unwrap();
    assert_eq!(s.gc_failed(false).unwrap(), 1);
    assert!(s.list_failed().unwrap().is_empty());
}

/// D-43: how many objects a copy took, each once.
#[test]
fn a_copied_closure_is_counted() {
    let tmp = tempfile::tempdir().unwrap();
    let NixSnapshot { s, input, lib, .. } = nix_snapshot(tmp.path());
    let refers = |to: &[Oh]| {
        let st = stage_dir(&s, "refers");
        for (i, oh) in to.iter().enumerate() {
            let target = format!("../../{}/data.tsv", oh.digest.sharded_path());
            symlink(target, st.payload().join(format!("r{i}"))).unwrap();
        }
        let scan = ScanSpec {
            candidates: to.iter().map(|oh| oh.digest).collect(),
            ..Default::default()
        };
        s.commit(&st, &scan).unwrap().oh
    };
    let mid = refers(&[input]);
    let top = refers(&[input, mid, lib.1]);
    let to = Store::init(&tmp.path().join("to"), InitOptions::default()).unwrap();
    assert_eq!(to.copy_closure_from(&s, [top, mid]).unwrap(), 4);
    assert_eq!(to.copy_closure_from(&s, [top, mid]).unwrap(), 0);
    assert!([top, mid, input, lib.1].iter().all(|oh| to.has_object(oh)));
}

/// D-51: a download into a shared store that broke off leaves files of the user who ran it.
/// Others can neither lock nor remove them, and need not.
#[test]
fn another_users_partial_is_not_ours() {
    let tmp = tempfile::tempdir().unwrap();
    let s = shared_store(tmp.path());
    let oh = Oh::new(Digest::of(b"x"));
    drop(s.partial(&oh).unwrap());
    assert_eq!(s.clear_partials().unwrap(), 1, "ours goes");
    // Root's, and not to be written to.
    let lock = s
        .root()
        .join(format!("cache/partial/{}.lock", oh.digest.to_hex()));
    symlink("/proc/version", &lock).unwrap();
    assert_eq!(s.gc(&GcOptions::default()).unwrap().partials_removed, 0);
    let ours = s.partial(&oh).unwrap();
    fs::write(ours.payload(), "half").unwrap();
    ours.finish();
    assert!(fs::symlink_metadata(&lock).is_ok());
}

fn ino(p: &Path) -> u64 {
    fs::metadata(p).unwrap().ino()
}

/// D-62, D-182: files are shared within a store only: never a link to what a stub leads to,
/// another store's file or the user's own.
#[test]
fn files_are_only_linked_within_a_store() {
    use xin_store::Ingested;
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let file = tmp.path().join("mine.txt");
    fs::write(&file, "mine").unwrap();
    let before = (mode(&file), mtime(&file), ino(&file));

    let (oh, _) = s.reference(&file, None, None).unwrap().unwrap();
    let renamed = s.store_renamed(&s, &oh, "r").unwrap().unwrap();
    assert_eq!(s.renamed_hash(&oh, "r").unwrap(), Some(renamed));
    assert_ne!(ino(&s.object_path(&renamed).join("r")), before.2);
    assert_eq!((mode(&file), mtime(&file), ino(&file)), before, "untouched");

    // An object of our own is linked; one of another store is copied.
    let own = s
        .commit(&stage_dir(&s, "x"), &ScanSpec::default())
        .unwrap()
        .oh;
    assert_eq!(
        s.store_renamed(&s, &own, "r").unwrap(),
        None,
        "not one file"
    );
    let st = s.stage().unwrap();
    fs::write(st.payload(), "own").unwrap();
    let own = s.commit(&st, &ScanSpec::default()).unwrap().oh;
    let at = |s: &Store, oh: &Oh| ino(&s.object_path(oh).join("r"));
    let linked = s.store_renamed(&s, &own, "r").unwrap().unwrap();
    assert_eq!(at(&s, &linked), ino(&s.object_path(&own)));
    let other = Store::init(&tmp.path().join("other"), InitOptions::default()).unwrap();
    assert_eq!(
        other.store_renamed(&s, &own, "r").unwrap(),
        Some(linked),
        "the same object"
    );
    assert_ne!(at(&other, &linked), at(&s, &linked));

    // An ingested tree that is glued in: what didn't change is copied from the source.
    let shared = shared_store(tmp.path());
    let data = tmp.path().join("data");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("same"), "same").unwrap();
    fs::write(data.join("changes"), "1").unwrap();
    let (first, _) = shared.ingest(&data).unwrap();
    let attached = [("lab".to_owned(), shared)];
    let (glued, how) = s.ingest_from(&data, &attached).unwrap();
    assert_eq!(
        (glued, how),
        (first, Ingested::Glued { from: "lab".into() })
    );
    fs::write(data.join("changes"), "2").unwrap();
    let (second, _) = s.ingest_from(&data, &attached).unwrap();
    assert_ne!(
        ino(&s.object_path(&second).join("same")),
        ino(&attached[0].1.object_path(&first).join("same"))
    );
}

/// D-62: a source whose files were touched is read once more, not every time.
#[test]
fn a_touched_source_is_read_once() {
    use xin_store::Ingested;
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let file = fs::canonicalize(tmp.path()).unwrap().join("data");
    fs::write(&file, "data").unwrap();
    let touch = |secs: u64| {
        let f = fs::File::options().write(true).open(&file).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    };
    touch(1000);
    let (oh, _) = s.ingest(&file).unwrap();
    assert!(s.ingest_source_holds(&file, &oh));
    touch(2000);
    assert!(!s.ingest_source_holds(&file, &oh), "by its stat alone");
    assert_eq!(s.ingest(&file).unwrap(), (oh, Ingested::Cached));
    assert!(s.ingest_source_holds(&file, &oh));

    // The same content seen by an ingest that had to copy it.
    let other = Store::init(&tmp.path().join("other"), InitOptions::default()).unwrap();
    other.copy_closure_from(&s, [oh]).unwrap();
    assert_eq!(other.ingest(&file).unwrap(), (oh, Ingested::Copied));
    assert!(other.ingest_source_holds(&file, &oh));

    // A reference: the same.
    let how = |s: &Store| s.reference(&file, None, Some(&oh)).unwrap().unwrap().1;
    let refs = Store::init(&tmp.path().join("refs"), InitOptions::default()).unwrap();
    assert_eq!(how(&refs), Referenced::Rehashed);
    assert_eq!(how(&refs), Referenced::Unchanged);
    touch(3000);
    assert_eq!(how(&refs), Referenced::Rehashed);
    assert_eq!(how(&refs), Referenced::Unchanged);
}

/// D-62: a reference to what an attached store has already leaves its stub.
#[test]
fn a_reference_keeps_a_glue_stub_that_works() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let project = Store::init(&tmp.path().join("p/.xin/store"), InitOptions::default()).unwrap();
    let file = tmp.path().join("data");
    fs::write(&file, "data").unwrap();
    let (oh, _) = shared.ingest(&file).unwrap();
    assert!(project.glue_closure(&shared, &[oh]).unwrap());
    let stub = fs::read_link(project.object_path(&oh)).unwrap();
    project.reference(&file, None, None).unwrap().unwrap();
    assert_eq!(fs::read_link(project.object_path(&oh)).unwrap(), stub);
    assert!(!project.is_reference(&oh));
    // One that leads nowhere is replaced.
    let id = project.root_id();
    assert!(shared.remove_project_root(&id).unwrap());
    let other = Store::open(shared.root(), None).unwrap();
    drop(shared);
    drop(project);
    other.gc(&GcOptions::default()).unwrap();
    let project = Store::open(&tmp.path().join("p/.xin/store"), None).unwrap();
    assert!(!project.available(&oh));
    project.reference(&file, None, None).unwrap().unwrap();
    assert!(project.is_reference(&oh) && project.available(&oh));
    // A stub that doesn't lead where the record says is no reference.
    let stub = project.object_path(&oh);
    fs::remove_file(&stub).unwrap();
    symlink("/elsewhere", &stub).unwrap();
    assert_eq!(project.reference_path(&oh), None);
}

/// D-42: Nix paths another process of a shared store uses keep their record, copy and root.
#[test]
fn gc_keeps_the_nix_paths_in_use() {
    let tmp = tempfile::tempdir().unwrap();
    let s = shared_store(tmp.path());
    let (path, copy) = import_copied(&s, "tool", vec![]);
    let user = Store::open(s.root(), None).unwrap();
    user.protect_nix([&path]).unwrap();
    // A process that uses nothing, and one whose directory is gone.
    let _idle = Store::open(s.root(), None).unwrap();
    // Not our own: we use what we committed until we end.
    drop(s);
    let s = Store::open(user.root(), None).unwrap();
    let r = s.gc(&GcOptions::default()).unwrap();
    assert!(r.deleted.is_empty() && r.nix_released.is_empty(), "{r:?}");
    assert_eq!(s.nix_copy(&path), Some(copy));
    assert_eq!(s.nix_root_links().unwrap().len(), 1);
    drop(user);
    let r = s.gc(&GcOptions::default()).unwrap();
    assert_eq!(r.nix_released, [path.basename()]);
    assert_eq!(r.deleted.len(), 1);
    assert_eq!(s.nix_copy(&path), None, "recorded, but not here");
    assert!(s.nix_root_links().unwrap().is_empty());

    // A store none was ever used in, and one whose directories can't be read.
    let roots = s.root().join("roots");
    fs::remove_dir_all(roots.join("nix")).unwrap();
    assert!(s.nix_root_links().unwrap().is_empty());
    fs::write(roots.join("nix"), "").unwrap();
    assert!(s.nix_root_links().is_err());
    fs::remove_file(roots.join("nix")).unwrap();
    fs::remove_dir_all(roots.join("tmp")).unwrap();
    s.gc(&GcOptions::default()).unwrap();
    fs::write(roots.join("tmp"), "").unwrap();
    assert!(s.gc(&GcOptions::default()).is_err());
    fs::remove_dir_all(&roots).unwrap();
    assert!(s.project_roots().unwrap().is_empty());
    fs::write(&roots, "").unwrap();
    assert!(s.project_roots().is_err());
}

/// D-14: a path has a root here while the link leads to it.
#[test]
fn a_nix_root_is_a_link_to_a_path_that_is_there() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let (path, _) = import_copied(&s, "tool", vec![]);
    assert!(!s.has_nix_root(&path), "it leads nowhere");
    let link = s.nix_root_link(&path).unwrap();
    fs::remove_file(&link).unwrap();
    symlink(tmp.path(), &link).unwrap();
    assert!(s.has_nix_root(&path));
    s.remove_nix_root(&path).unwrap();
    assert!(!s.has_nix_root(&path));
}

/// D-10, D-43: a stub is made once, and an object replaced by one is there all the same.
#[test]
fn a_stub_replaces_an_object_once() {
    let tmp = tempfile::tempdir().unwrap();
    let shared = shared_store(tmp.path());
    let project = Store::init(&tmp.path().join("p/.xin/store"), InitOptions::default()).unwrap();
    let other = Store::init(&tmp.path().join("other"), InitOptions::default()).unwrap();
    let make = |s: &Store| {
        s.commit(&stage_dir(s, "x"), &ScanSpec::default())
            .unwrap()
            .oh
    };
    let oh = make(&shared);
    assert_eq!((make(&project), make(&other)), (oh, oh));
    assert!(project.replace_with_glue(&oh, &shared).unwrap());
    assert!(project.is_glue(&oh) && project.available(&oh));
    assert_eq!(shared.project_roots().unwrap()[0].objects, [oh].into());
    assert!(!project.replace_with_glue(&oh, &shared).unwrap(), "it is");
    // Into another store: that is a change.
    assert!(project.replace_with_glue(&oh, &other).unwrap());
    let target = fs::canonicalize(other.object_path(&oh)).unwrap();
    assert_eq!(fs::read_link(project.object_path(&oh)).unwrap(), target);

    // Making a stub that is there changes nothing; one that can't be made is an error.
    project.add_glue(&oh, &shared).unwrap();
    assert_eq!(fs::read_link(project.object_path(&oh)).unwrap(), target);
    // A manifest that a GC kept goes: the stub reads the other store's.
    let empty = Store::init(&tmp.path().join("empty"), InitOptions::default()).unwrap();
    make(&empty);
    empty.forget(&[oh].into(), false, false).unwrap();
    assert!(empty.manifest_path(&oh).exists());
    let shard = empty.object_path(&oh).parent().unwrap().to_owned();
    fs::set_permissions(&shard, Permissions::from_mode(0o500)).unwrap();
    assert!(empty.add_glue(&oh, &shared).is_err());
    fs::set_permissions(&shard, Permissions::from_mode(0o700)).unwrap();
    empty.add_glue(&oh, &shared).unwrap();
    assert!(!empty.manifest_path(&oh).exists() && empty.available(&oh));

    // A store without any object has no stubs; one that can't be read is an error.
    assert_eq!(empty.repoint_glue(&other).unwrap(), 0);
    fs::remove_dir_all(empty.root().join("o")).unwrap();
    assert_eq!(empty.object_count(), 0);
    assert!(empty.stubs_into(&shared).unwrap().is_empty());
    fs::write(empty.root().join("o"), "").unwrap();
    assert!(empty.stubs_into(&shared).is_err());
}

/// D-79: a failed attempt is kept with its logs, and can be changed; a later one adds to it.
#[test]
fn a_failed_attempt_is_kept_with_its_logs() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let ih = Ih::parse(&format!("ih_{}", "cd".repeat(32))).unwrap();
    let st = stage_dir(&s, "x");
    // As a commit that failed leaves it: sealed.
    for (p, m) in [("sub/run.sh", 0o500), ("data.tsv", 0o400), ("sub", 0o500)] {
        fs::set_permissions(st.payload().join(p), Permissions::from_mode(m)).unwrap();
    }
    let rel = s.keep_failed(st, &ih, "1-x", "out").unwrap();
    let [stdout, stderr] = ["said", "warned"].map(|t| s.put_log(t.as_bytes()).unwrap());
    s.link_failed_logs(&rel, &stdout, &stderr).unwrap();
    let dir = s.root().join(&rel);
    for (name, log) in [("stdout.log.zst", stdout), ("stderr.log.zst", stderr)] {
        assert_eq!(
            fs::canonicalize(dir.join(name)).unwrap(),
            fs::canonicalize(s.log_path(&log)).unwrap()
        );
    }
    fs::write(dir.join("out/data.tsv"), "changed").unwrap();
    fs::write(dir.join("out/sub/new"), "").unwrap();
    assert_eq!(mode(&dir.join("out/sub/run.sh")) & 0o700, 0o700);
    // A name that is taken by something else is an error, and the stage stays whole.
    fs::create_dir_all(s.root().join(&rel).join("other/x")).unwrap();
    assert!(
        s.keep_failed(stage_dir(&s, "y"), &ih, "1-x", "other")
            .is_err()
    );

    assert_eq!(s.gc_failed(true).unwrap(), 1, "a dry run");
    assert!(dir.exists());
    assert_eq!(s.gc_failed(false).unwrap(), 1);
    assert!(!dir.exists());
}

/// An error that isn't "there already" or "not there" is one, not taken for either.
#[test]
fn other_errors_are_not_mistaken_for_there_or_not_there() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let commit = |s: &Store, marker: &str| {
        s.commit(&stage_dir(s, marker), &ScanSpec::default())
            .map(|c| c.oh)
    };
    let named = |e: Report<StoreError>, p: &Path| {
        let e = e.to_string();
        assert!(e.contains(p.to_str().unwrap()), "{e}");
    };
    let set = |p: &Path, mode| fs::set_permissions(p, Permissions::from_mode(mode)).unwrap();
    let oh = commit(&s, "x").unwrap();
    let ih = s
        .put_recipe(&Value::object([("v", Value::Int(1))]))
        .unwrap();

    // Where an object goes: a directory we can't write to.
    let shard = s.object_path(&oh).parent().unwrap().to_owned();
    s.forget(&[oh].into(), false, true).unwrap();
    set(&shard, 0o500);
    named(commit(&s, "x").unwrap_err(), &shard);
    let st = s.stage().unwrap();
    fs::write(st.payload(), "single").unwrap();
    let file = xin_store::hash_path(&st.payload()).unwrap().oh();
    let file_shard = s.object_path(&file).parent().unwrap().to_owned();
    fs::create_dir_all(&file_shard).unwrap();
    set(&file_shard, 0o500);
    named(
        s.commit(&st, &ScanSpec::default()).map(drop).unwrap_err(),
        &file_shard,
    );
    set(&shard, 0o700);
    set(&file_shard, 0o700);

    // Objects and manifests that can't be removed.
    assert_eq!(commit(&s, "x").unwrap(), oh);
    set(&shard, 0o500);
    assert!(s.trash(&oh).is_err());
    set(&shard, 0o700);
    assert!(s.trash(&oh).unwrap());
    assert!(!s.trash(&oh).unwrap(), "gone already");
    let manifests = s.manifest_path(&oh).parent().unwrap().to_owned();
    set(&manifests, 0o500);
    assert!(s.trash_with_manifest(&oh).is_err());
    set(&manifests, 0o700);
    s.trash_with_manifest(&oh).unwrap();
    s.trash_with_manifest(&oh).unwrap();

    // Claims and other results.
    let claim = s
        .root()
        .join(format!("r/{}.json", ih.digest.sharded_path()));
    assert!(s.lookup(&ih).unwrap().is_none());
    fs::create_dir_all(&claim).unwrap();
    named(s.lookup(&ih).unwrap_err(), &claim);
    let alt = claim.with_extension("alt");
    fs::write(&alt, "").unwrap();
    named(s.alternates(&ih).unwrap_err(), &alt);

    // A directory of the store that is a file.
    let logs = s.root().join("l");
    let _ = fs::remove_dir_all(&logs);
    fs::write(&logs, "").unwrap();
    assert!(s.put_log(b"x").is_err());

    // A store below a file, and below a directory we can't write to.
    fs::write(tmp.path().join("file"), "").unwrap();
    let init = |p: &str| Store::init(&tmp.path().join(p), InitOptions::default());
    assert!(init("file/store").is_err());
    let closed = tmp.path().join("closed");
    fs::create_dir(&closed).unwrap();
    set(&closed, 0o500);
    assert!(init("closed/store").is_err());
    set(&closed, 0o700);
}

/// D-94: an upgrade counts what it converts, and an empty store has nothing to convert.
#[test]
fn an_upgrade_counts_manifests() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, n) in [("three", 3), ("none", 0)] {
        let s = Store::init(&tmp.path().join(name), InitOptions::default()).unwrap();
        for i in 0..n {
            s.commit(&stage_dir(&s, &i.to_string()), &ScanSpec::default())
                .unwrap();
        }
        assert_eq!(s.object_count(), n);
        let root = s.root().to_owned();
        as_format_1(&s);
        drop(s);
        if n == 0 {
            fs::remove_dir_all(root.join("m")).unwrap();
        }
        let up = store::upgrade(&root).unwrap();
        assert_eq!((up.from, up.manifests), (1, n));
        assert!(Store::open(&root, None).is_ok());
        assert!(tmp_is_empty(&Store::open(&root, None).unwrap()));
    }
    // Manifests that can't be read are an error.
    let s = Store::init(&tmp.path().join("odd"), InitOptions::default()).unwrap();
    let root = s.root().to_owned();
    as_format_1(&s);
    drop(s);
    let _ = fs::remove_dir_all(root.join("m"));
    fs::write(root.join("m"), "").unwrap();
    assert!(store::upgrade(&root).is_err());
}

/// D-51: what was received is thrown away on request, and the next one starts anew.
#[test]
fn a_bad_partial_is_discarded() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let p = s.partial(&Oh::new(Digest::of(b"x"))).unwrap();
    fs::create_dir(p.payload()).unwrap();
    fs::write(p.payload().join("f"), "bad").unwrap();
    p.discard().unwrap();
    assert!(!p.payload().exists());
    p.discard().unwrap();
}

/// D-181: the file of an object as Nix gets it.
#[test]
fn a_file_for_nix_has_its_own_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let file = tmp.path().join("f");
    fs::write(&file, "data").unwrap();
    let (oh, _) = s.ingest_named(&file, Some("f"), &[]).unwrap();
    let (path, hash) = s.nix_file(&oh, "f").unwrap().unwrap();
    assert_eq!(
        path,
        fs::canonicalize(s.object_path(&oh).join("f")).unwrap()
    );
    assert_eq!(hash, xin_store::nar::nar_hash(&file).unwrap());
    assert_ne!(hash, s.object_nar_hash(&oh).unwrap());
    assert_eq!(s.nix_file(&oh, "g").unwrap(), None);
}

/// The runs of a job come oldest first, also those recorded within one second: their names
/// have only the second and a random part.
#[test]
fn runs_within_a_second_come_oldest_first() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::init(&tmp.path().join("store"), Default::default()).unwrap();
    let ih = Value::str("job").encode_with_id::<Ih>().1;
    for ms in 0..12 {
        s.put_exec_record(&ih, &Value::object([("start_ms", Value::Int(ms))]))
            .unwrap();
    }
    let order: Vec<Value> = s
        .exec_records(&ih)
        .unwrap()
        .into_iter()
        .map(|(_, r)| match r {
            Value::Object(m) => m["start_ms"].clone(),
            _ => panic!("a record"),
        })
        .collect();
    assert_eq!(order, (0..12).map(Value::Int).collect::<Vec<_>>());
}
