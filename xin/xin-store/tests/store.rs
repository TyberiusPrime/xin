//! Store creation, opening, the commit protocol and realisation claims.

use std::collections::BTreeMap;
use std::fs::Permissions;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use fs_err as fs;
use fs_err::os::unix::fs::symlink;
use std::path::Path;

use xin_store::*;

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
    drop(s);

    let s = Store::open(&tmp.path().join("store"), Some(&id)).unwrap();
    assert_eq!(s.header().read, ReadPolicy::Group);
    assert!(!s.header().shared);

    assert!(matches!(
        Store::open(&tmp.path().join("store"), Some("other")),
        Err(StoreError::WrongStore { .. })
    ));
    assert!(matches!(Store::open(tmp.path(), None), Err(StoreError::NotAStore(_))));
    assert!(matches!(
        Store::init(&tmp.path().join("store"), InitOptions::default()),
        Err(StoreError::NotEmpty(_))
    ));
}

#[test]
fn unknown_header_version_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let h = s.root().join("xin-store.json");
    let text = fs::read_to_string(&h).unwrap().replace("\"xin_store\": 1", "\"xin_store\": 2");
    fs::set_permissions(&h, Permissions::from_mode(0o640)).unwrap();
    fs::write(&h, text).unwrap();
    assert!(matches!(Store::open(s.root(), None), Err(StoreError::BadHeader { .. })));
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
    // Manifest: deterministic (pretty-printed, D-40), names the object.
    let m = fs::read(s.manifest_path(&c.oh)).unwrap();
    let v = Value::decode_lenient(&m).unwrap();
    let Value::Object(map) = &v else { panic!() };
    assert_eq!(map["oh"], Value::str(c.oh.to_string()));
    assert_eq!(m, store::manifest_value(&c.node, &c.refs, &c.nix_refs).pretty());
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
    assert!(s.commit(&{ st }, &ScanSpec::default()).unwrap().already_present);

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
    let a = s.commit(&stage_dir(&s, "same"), &ScanSpec::default()).unwrap();
    let b = s.commit(&stage_dir(&s, "same"), &ScanSpec::default()).unwrap();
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
                let c = s.commit(&stage_dir(&s, "race"), &ScanSpec::default()).unwrap();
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
    let c = s.commit(&stage_dir(&s, "crash"), &ScanSpec::default()).unwrap();
    let mpath = s.manifest_path(&c.oh);
    let original = fs::read(&mpath).unwrap();
    fs::remove_file(&mpath).unwrap(); // simulate: object placed, manifest never written
    assert!(!s.has_object(&c.oh));

    let again = s.commit(&stage_dir(&s, "crash"), &ScanSpec::default()).unwrap();
    assert!(again.already_present);
    assert_eq!(fs::read(&mpath).unwrap(), original);
}

#[test]
fn references_and_closure_invariant() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let dep = s.commit(&stage_dir(&s, "dep"), &ScanSpec::default()).unwrap().oh;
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
    let Value::Object(m) = Value::decode_lenient(&fs::read(s.manifest_path(&c.oh)).unwrap()).unwrap() else { panic!() };
    assert_eq!(m["refs"], Value::Array(vec![Value::str(dep.to_string())]));

    // Referencing something not in the store violates D-10.
    let st = s.stage().unwrap();
    fs::write(st.payload(), format!("see {}", missing.digest.to_hex())).unwrap();
    assert!(matches!(s.commit(&{ st }, &spec), Err(StoreError::MissingRef(id)) if id == missing));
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
    fs::write(st.payload().join("log.txt"), "reading /xin-1a2b3c/o/ab/cd/x").unwrap();
    match s.commit(&{ st }, &spec) {
        Err(StoreError::Capture { captures, total }) => {
            assert_eq!(total, 1);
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
    let a = s.commit(&stage_dir(&s, "a"), &ScanSpec::default()).unwrap().oh;
    let b = s.commit(&stage_dir(&s, "b"), &ScanSpec::default()).unwrap().oh;
    let ih = Value::object([("v", Value::Int(1))]).encode_with_id(HashKind::Ih).1;
    let outs = |oh: Id| BTreeMap::from([("out".to_owned(), oh)]);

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
    let alt_dir = s.root().join("r").join(format!("{}.alt", ih.digest.sharded_path()));
    assert_eq!(fs::read_dir(alt_dir).unwrap().count(), 1);

    // Outputs must be committed first (ordering invariant, D-28).
    let ghost = Node::file(false, b"ghost").oh();
    let ih2 = Value::object([("v", Value::Int(2))]).encode_with_id(HashKind::Ih).1;
    assert!(matches!(
        s.claim(&ih2, &outs(ghost), None),
        Err(StoreError::OutputNotCommitted(_))
    ));
}

#[test]
fn trash_and_owner_sweep() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let c = s.commit(&stage_dir(&s, "doomed"), &ScanSpec::default()).unwrap();
    assert!(s.trash(&c.oh).unwrap());
    assert!(!s.has_object(&c.oh));
    assert!(!s.object_path(&c.oh).exists());
    let shard = s.object_path(&c.oh).parent().unwrap().to_owned();
    assert_eq!(fs::read_dir(&shard).unwrap().count(), 1, "trash entry present");
    drop(s);

    // Opening sweeps trash we own.
    let s = Store::open(&tmp.path().join("store"), None).unwrap();
    assert_eq!(fs::read_dir(&shard).unwrap().count(), 0);
    drop(s);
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
    fs::set_permissions(root.join("tmp/deadlease/stage/obj"), Permissions::from_mode(0o500)).unwrap();
    let other_host = Value::object([("host", Value::str("elsewhere")), ("pid", Value::Int(1))]);
    fs::write(root.join("roots/tmp/otherlease"), other_host.encode()).unwrap();

    let _s = Store::open(&root, None).unwrap();
    assert!(!root.join("roots/tmp/deadlease").exists());
    assert!(!root.join("tmp/deadlease").exists());
    assert!(root.join("roots/tmp/otherlease").exists(), "other hosts are only reported");
}

#[test]
fn destroy_store() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let c = s.commit(&{ stage_dir(&s, "x") }, &ScanSpec::default()).unwrap();
    assert!(s.has_object(&c.oh));
    assert_eq!(s.object_count(), 1);
    let root = s.root().to_owned();

    // Another live handle (same process here, but its own lease) blocks removal.
    let other = Store::open(&root, None).unwrap();
    let s = match s.destroy(false) {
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
    let (tool, lib) = (p("rcykw2a14017igsv3jnkvd66dyb8krn6-tool"), p("shlmbv0gl2pdannqp2ngdpjh3i69isma-lib"));
    let spec = ScanSpec {
        nix: [(tool.hash_part(), tool.clone()), (lib.hash_part(), lib.clone())].into(),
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
    match s.commit(&job_output(), &spec) {
        Err(StoreError::NixNotImported(x)) => assert_eq!(x, tool),
        other => panic!("{other:?}"),
    }

    // Import both as copies (rooted would need the host's /nix/store).
    let record = |path: &NixPath, refs: Vec<NixPath>| {
        let copy = s.commit(&{ stage_dir(&s, path.basename()) }, &ScanSpec::default()).unwrap().oh;
        NixImport { path: path.clone(), nar_hash: "sha256-x".into(), nar_size: 1, refs, sigs: vec![], mode: ImportMode::Copied(copy) }
    };
    s.put_nix_import(&record(&lib, vec![])).unwrap();
    s.put_nix_import(&record(&tool, vec![lib.clone()])).unwrap();
    assert!(s.nix_available(&tool));
    assert_eq!(s.nix_closure([tool.clone()]).unwrap(), [tool.clone(), lib.clone()].into());

    let c = s.commit(&job_output(), &spec).unwrap();
    assert_eq!(c.nix_refs, [tool.clone()].into(), "only what the content mentions");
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
    assert_eq!(oh, xin_store::hash_path(&data).unwrap().oh(), "same hash as the original tree");
    let obj = s.object_path(&oh);
    assert_eq!(fs::read_link(obj.join("sub/link")).unwrap(), Path::new("../a.tsv"));
    assert!(fs::metadata(obj.join("sub/run.sh")).unwrap().permissions().mode() & 0o100 != 0);
    // Not a hardlink of the user's file.
    assert_ne!(fs::metadata(obj.join("a.tsv")).unwrap().ino(), fs::metadata(data.join("a.tsv")).unwrap().ino());

    assert_eq!(s.ingest(&data).unwrap(), (oh, Ingested::Cached));
    fs::write(data.join("a.tsv"), "1\t3\n").unwrap();
    let (oh2, how2) = s.ingest(&data).unwrap();
    assert_eq!(how2, Ingested::Copied);
    assert_ne!(oh2, oh);

    // A single file.
    let (f, _) = s.ingest(&data.join("a.tsv")).unwrap();
    assert_eq!(fs::read_to_string(s.object_path(&f)).unwrap(), "1\t3\n");
}

#[test]
fn producers_index() {
    use xin_store::Producer;
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let out = s.commit(&{ stage_dir(&s, "same output") }, &ScanSpec::default()).unwrap().oh;
    let ih = |n: &[u8]| Id::new(HashKind::Ih, xin_store::Digest::of(n));
    // Two different jobs with identical output (early cutoff), and a conflicting claim.
    s.claim(&ih(b"job1"), &[("out".into(), out)].into(), None).unwrap();
    s.claim(&ih(b"job2"), &[("out".into(), out)].into(), None).unwrap();
    let other = s.commit(&{ stage_dir(&s, "other") }, &ScanSpec::default()).unwrap().oh;
    s.claim(&ih(b"job1"), &[("out".into(), other)].into(), None).unwrap();

    let mut want = vec![Producer::Job(ih(b"job1")), Producer::Job(ih(b"job2"))];
    want.sort();
    assert_eq!(s.producers(&out).unwrap(), want);
    assert_eq!(s.producers(&other).unwrap(), vec![Producer::Job(ih(b"job1"))], "alternate claims count");

    let data = tmp.path().join("data.tsv");
    fs::write(&data, "x").unwrap();
    let (ing, _) = s.ingest(&data).unwrap();
    let p = s.producers(&ing).unwrap();
    assert!(matches!(&p[..], [Producer::Ingest { path, .. }] if path.as_slice() == data.as_os_str().as_encoded_bytes()), "{p:?}");
    assert!(s.exec_records(&ih(b"job1")).unwrap().is_empty());
}

#[test]
fn snapshots_history_bookmarks() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    assert_eq!(s.head().unwrap(), None);
    let a = s.put_snapshot(&Value::object([("v", Value::Int(1)), ("n", Value::Int(1))])).unwrap();
    let b = s.put_snapshot(&Value::object([("v", Value::Int(1)), ("n", Value::Int(2))])).unwrap();
    assert_eq!(a.kind, HashKind::Snap);
    s.advance_head(&a).unwrap();
    s.advance_head(&b).unwrap();
    s.advance_head(&a).unwrap(); // e.g. a rollback: history keeps all three
    assert_eq!(s.head().unwrap(), Some(a));
    let h: Vec<Id> = s.history().unwrap().iter().map(|e| e.snap).collect();
    assert_eq!(h, vec![a, b, a]);
    assert_eq!(s.snapshot(&b).unwrap(), Value::object([("v", Value::Int(1)), ("n", Value::Int(2))]));

    s.set_bookmark("submitted-v1", &b).unwrap();
    assert_eq!(s.bookmark("submitted-v1").unwrap(), Some(b));
    assert_eq!(s.bookmarks().unwrap(), vec![("submitted-v1".to_string(), b)]);
    assert!(s.set_bookmark("../x", &b).is_err());
    assert!(s.delete_bookmark("submitted-v1").unwrap());
    assert_eq!(s.bookmark("submitted-v1").unwrap(), None);

    let cfg = s.put_bytes_object(b"{\"xin\":1}").unwrap();
    assert_eq!(fs::read(s.object_path(&cfg)).unwrap(), b"{\"xin\":1}");
}

#[test]
fn gc_keeps_what_snapshots_need() {
    let tmp = tempfile::tempdir().unwrap();
    let s = new_store(tmp.path());
    let claim = |marker: &str, refs: &[Id]| -> (Id, Id) {
        let st = s.stage().unwrap();
        let p = st.payload();
        fs::create_dir(&p).unwrap();
        fs::write(p.join("data.tsv"), marker).unwrap();
        for (i, r) in refs.iter().enumerate() {
            symlink(format!("../../{}/data.tsv", r.digest.sharded_path()), p.join(format!("ref{i}"))).unwrap();
        }
        let spec = ScanSpec {
            candidates: refs.iter().map(|r| r.digest).collect(),
            ..Default::default()
        };
        let oh = s.commit(&st, &spec).unwrap().oh;
        let ih = s.put_recipe(&Value::object([("v", Value::Int(1)), ("m", Value::str(marker))])).unwrap();
        s.claim(&ih, &[("out".to_owned(), oh)].into(), None).unwrap();
        (ih, oh)
    };
    let dep = s.commit(&stage_dir(&s, "dep"), &ScanSpec::default()).unwrap().oh;
    let (ih_live, live) = claim("live", &[dep]);
    let (ih_old, old) = claim("old", &[]);
    let data = tmp.path().join("raw.txt");
    fs::write(&data, "raw data\n").unwrap();
    let (ingested, _) = s.ingest(&data).unwrap();
    let graph = s.put_bytes_object(b"{\"xin\":1}").unwrap();
    let job = |ih: Id, oh: Id| Value::object([("state", Value::str("built")), ("ih", Value::id(ih)), ("outputs", Value::object([("out", Value::id(oh))]))]);
    let snap = s
        .put_snapshot(&Value::object([
            ("v", Value::Int(1)),
            ("graph", Value::id(graph)),
            ("config_before", Value::Null),
            ("config_after", Value::Null),
            ("jobs", Value::object([("a", job(ih_live, live))])),
        ]))
        .unwrap();
    s.advance_head(&snap).unwrap();
    // A kept failure and an unused Nix root.
    fs::create_dir_all(s.root().join(format!("failed/{}/1-x/out", ih_old.digest.to_hex()))).unwrap();
    let nix_root = s.root().join("roots/nix/0123456789abcdfghijklmnpqrsvwxyz-unused");
    fs::create_dir_all(nix_root.parent().unwrap()).unwrap();
    symlink("/nix/store/0123456789abcdfghijklmnpqrsvwxyz-unused", &nix_root).unwrap();

    // Another process with the store open: no GC.
    let other = Store::open(s.root(), None).unwrap();
    assert!(matches!(s.gc(&GcOptions::default()), Err(StoreError::InUse(1))));
    drop(other);

    let dry = s.gc(&GcOptions { dry_run: true, ..Default::default() }).unwrap();
    assert_eq!(dry.deleted.iter().map(|(o, _)| *o).collect::<Vec<_>>(), vec![old]);
    assert_eq!(dry.dead_ingests.iter().map(|d| d.oh).collect::<Vec<_>>(), vec![ingested]);
    assert_eq!(dry.dead_ingests[0].sources[0].0, data.as_os_str().as_encoded_bytes());
    assert_eq!(dry.kept.len(), 1);
    assert!(s.has_object(&old), "a dry run deletes nothing");

    let r = s.gc(&GcOptions::default()).unwrap();
    assert_eq!(r.deleted.len(), 1);
    assert_eq!(r.live_objects, 3, "live, its dependency, the graph");
    assert_eq!(r.nix_released, vec!["0123456789abcdfghijklmnpqrsvwxyz-unused".to_owned()]);
    assert_eq!(r.failed_removed, 1);
    assert!(!s.has_object(&old) && !s.object_path(&old).exists());
    assert!(s.has_object(&live) && s.has_object(&dep) && s.has_object(&graph) && s.has_object(&ingested));
    assert!(fs::symlink_metadata(&nix_root).is_err());
    assert!(s.list_failed().unwrap().is_empty());
    assert!(!s.root().join(xin_store::gc::GC_LOCK).exists());
    // The realisation survives: a later build of `old` is a rebuild, not a new job.
    assert!(s.lookup(&ih_old).unwrap().is_some());

    let r = s.gc(&GcOptions { remove_ingested: true, ..Default::default() }).unwrap();
    assert_eq!(r.deleted.iter().map(|(o, _)| *o).collect::<Vec<_>>(), vec![ingested]);
    assert!(!s.has_object(&ingested));
    // Its ingest cache entry no longer short-cuts: ingesting copies again.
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
