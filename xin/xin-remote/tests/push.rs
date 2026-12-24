//! Pushing results into another store (D-52), sender and receiver joined by pipes as ssh
//! would join them: the closure, the Nix paths it references as copied imports, recipe,
//! record and claim; only what is missing; then served and signed like any claim.

#[macro_use]
mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use fs_err as fs;
use xin_remote::push::{receive, send};
use xin_remote::{PushJob, Pushed, Remote, SecretKey, Server};
use xin_store::{
    Digest, Ih, ImportMode, InitOptions, NixImport, NixPath, Oh, ScanSpec, Store, Value,
};

fn push(from: &Store, to: &Store, jobs: &[PushJob]) -> Pushed {
    let (r1, w1) = std::io::pipe().unwrap();
    let (r2, w2) = std::io::pipe().unwrap();
    std::thread::scope(|s| {
        let receiver = s.spawn(move || receive(to, r1, w2));
        let pushed = send(from, jobs, "lab", r2, w1).unwrap();
        receiver.join().unwrap().unwrap();
        pushed
    })
}

/// The Nix store path of the bootstrap busybox, if the dev shell set it.
fn a_nix_path() -> Option<NixPath> {
    let bb = std::env::var("XIN_BOOTSTRAP").ok()?;
    let p: String = bb.split('/').take(4).collect::<Vec<_>>().join("/");
    NixPath::new(&p).ok()
}

#[test]
fn push_copies_the_closure_nix_paths_and_claims() {
    let tmp = tempfile::tempdir().unwrap();
    let project = Store::init(&tmp.path().join("project"), InitOptions::default()).unwrap();
    let server = Store::init(&tmp.path().join("server"), InitOptions::default()).unwrap();

    // `a`: data; `b` references `a` and (if we have one) a Nix path.
    let a_dir = tmp.path().join("a");
    fs::create_dir_all(a_dir.join("sub")).unwrap();
    fs::write(a_dir.join("sub/data"), "x".repeat(100_000)).unwrap();
    let (a, _) = project.ingest_from(&a_dir, &[]).unwrap();
    let nix = a_nix_path();
    let mut scan = ScanSpec {
        candidates: [a.digest].into(),
        nix: Default::default(),
        forbidden: vec![],
    };
    let mut text = format!("uses {}\n", a.digest.to_hex());
    if let Some(p) = &nix {
        project
            .put_nix_import(&NixImport {
                path: p.clone(),
                // As Nix records it (`nar.rs` is checked against `nix hash path`).
                nar_hash: xin_store::nar::nar_hash(p.as_path()).unwrap(),
                nar_size: 1,
                refs: vec![],
                sigs: vec![],
                mode: ImportMode::Rooted,
            })
            .unwrap();
        text.push_str(&format!("and {p}/bin/busybox\n"));
        scan.nix.insert(p.hash_part(), p.clone());
    } else {
        eprintln!("XIN_BOOTSTRAP unset: no Nix path in this test");
    }
    let st = project.stage().unwrap();
    fs::write(st.payload(), text).unwrap();
    let b = project.commit(&st, &scan).unwrap().oh;
    let ih = Ih::new(Digest::of(b"job"));
    let outputs: BTreeMap<String, Oh> = [("out".to_owned(), b)].into();
    project.claim(&ih, &outputs, None).unwrap();
    let jobs = [PushJob {
        job: "report".into(),
        ih,
        outputs: outputs.clone(),
    }];

    let pushed = push(&project, &server, &jobs);
    assert_eq!(
        (pushed.objects, pushed.nix),
        (2, usize::from(nix.is_some())),
        "{pushed:?}"
    );
    assert_eq!(pushed.claims, [("report".to_owned(), "new".to_owned())]);
    assert_eq!(pushed.store_id, server.header().store_id);
    assert!(server.has_object(&a) && server.has_object(&b));
    assert_eq!(server.refs(&b).unwrap(), [a]);
    assert_eq!(server.lookup_many(&[ih]).unwrap()[&ih].outputs, outputs);
    if let Some(p) = &nix {
        // A copy, usable from that store alone (D-47), with the record's metadata.
        let rec = server.nix_import(p).unwrap().unwrap();
        let ImportMode::Copied(copy) = rec.mode else {
            panic!("{rec:?}")
        };
        assert!(server.has_object(&copy));
        assert_eq!(
            rec.nar_hash,
            project.nix_import(p).unwrap().unwrap().nar_hash
        );
        assert_eq!(
            fs::read(server.object_path(&copy).join("bin/busybox")).unwrap(),
            fs::read(p.as_path().join("bin/busybox")).unwrap()
        );
        assert_eq!(server.nix_refs(&b).unwrap(), std::slice::from_ref(p));
    }
    // Logged on both sides.
    for s in [&project, &server] {
        let recs = s.exec_records(&ih).unwrap();
        assert!(
            recs.iter().any(
                |(_, r)| matches!(r, Value::Object(m) if m.get("kind") == Some(&Value::str("copy")))
            ),
            "{recs:?}"
        );
    }

    // Again: nothing to send, the claim is the same.
    let again = push(&project, &server, &jobs);
    assert_eq!((again.objects, again.nix, again.bytes), (0, 0, 0));
    assert_eq!(again.claims, [("report".to_owned(), "same".to_owned())]);

    // A job whose output isn't here is refused before anything is sent.
    let gone = Oh::new(Digest::of(b"gone"));
    let (r1, w1) = std::io::pipe().unwrap();
    let (r2, w2) = std::io::pipe().unwrap();
    let bad = [PushJob {
        job: "lost".into(),
        ih,
        outputs: [("out".to_owned(), gone)].into(),
    }];
    std::thread::scope(|s| {
        let receiver = s.spawn(|| receive(&server, r1, w2));
        let e = send(&project, &bad, "lab", r2, w1).unwrap_err();
        snap!(e.to_string(), @"lost: its output oh_[hash] is not here");
        assert!(
            receiver.join().unwrap().is_err(),
            "the receiver sees the sender go"
        );
    });

    // A Nix path that isn't what Nix recorded is refused, and nothing of it is kept.
    if let Some(p) = &nix {
        let liar = Store::init(&tmp.path().join("liar"), InitOptions::default()).unwrap();
        let mut rec = project.nix_import(p).unwrap().unwrap();
        rec.nar_hash = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into();
        liar.put_nix_import(&rec).unwrap();
        let ingested = liar.ingest_from(&a_dir, &[]).unwrap().0;
        assert_eq!(ingested, a);
        let st = liar.stage().unwrap();
        fs::write(
            st.payload(),
            format!("uses {}\nand {p}/bin/busybox\n", a.digest.to_hex()),
        )
        .unwrap();
        assert_eq!(liar.commit(&st, &scan).unwrap().oh, b);
        liar.claim(&ih, &outputs, None).unwrap();
        let fresh = Store::init(&tmp.path().join("fresh"), InitOptions::default()).unwrap();
        let (r1, w1) = std::io::pipe().unwrap();
        let (r2, w2) = std::io::pipe().unwrap();
        std::thread::scope(|s| {
            let receiver = s.spawn(|| receive(&fresh, r1, w2));
            let e = send(&liar, &jobs, "lab", r2, w1).unwrap_err().to_string();
            snap!(e.replace(&p.to_string(), "[nixpath]"), @"the receiving store: [nixpath]: its NAR hash is sha256-[hash], but Nix recorded sha256-[hash]");
            assert!(receiver.join().unwrap().is_err());
        });
        assert!(fresh.nix_import(p).unwrap().is_none());
        assert!(fresh.lookup_many(&[ih]).unwrap().is_empty());
    }

    // The server hands the pushed claim out, signed.
    let key = SecretKey::generate("lab-1").unwrap();
    let public = key.public();
    let srv = Arc::new(
        Server::bind(
            "127.0.0.1:0",
            Store::open(server.root(), None).unwrap(),
            key,
            2,
        )
        .unwrap(),
    );
    let url = format!("http://{}", srv.addr().unwrap());
    std::thread::spawn({
        let s = srv.clone();
        move || s.run()
    });
    let l = Remote::new("lab", &url, vec![public], &tmp.path().join("marks")).lookup_many(&[ih]);
    assert_eq!(l.hits[&ih].outputs, outputs);
    srv.stop();
}

fn message(v: &Value) -> Vec<u8> {
    let b = v.pretty();
    [&u32::try_from(b.len()).unwrap().to_be_bytes()[..], &b].concat()
}

fn obj<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::object(fields)
}

/// Why the receiver stops at this input; it tells the sender the same.
fn refused(to: &Store, input: &[u8]) -> String {
    let mut out = Vec::new();
    let e = receive(to, input, &mut out).unwrap_err().to_string();
    let said = message(&obj([("error", Value::str(&e))]));
    assert!(out.ends_with(&said), "{e}");
    e
}

/// D-52: the receiver checks everything it is sent.
#[test]
fn a_receiver_stops_at_what_is_wrong() {
    let tmp = tempfile::tempdir().unwrap();
    let init = |name: &str| Store::init(&tmp.path().join(name), InitOptions::default()).unwrap();
    let (from, to) = (init("from"), init("to"));
    let ingest = |s: &Store, text: &str| {
        fs::write(tmp.path().join("data"), text).unwrap();
        s.ingest_from(&tmp.path().join("data"), &[]).unwrap().0
    };
    let (new, there) = (ingest(&from, "new"), ingest(&to, "there"));
    let manifest = |oh: &Oh| Value::Object(from.wire_manifest(oh).unwrap());

    let hello = message(&obj([("xin-push", Value::Int(1))]));
    let nix = "/nix/store/00000000000000000000000000000000-none";
    let have = message(&obj([(
        "have?",
        obj([
            (
                "objects",
                Value::Array(vec![Value::id(new), Value::id(there)]),
            ),
            ("nix", Value::Array(vec![Value::str(nix)])),
        ]),
    )]));
    let start = [&hello[..], &have].concat();
    let then = |v: &Value| refused(&to, &[&start[..], &message(v)].concat());

    // Framing.
    snap!(refused(&to, b""), @"push protocol: the sender hung up");
    snap!(refused(&to, &hello[..10]), @"failed to fill whole buffer");
    snap!(refused(&to, &0x4000_0001_u32.to_be_bytes()), @"push protocol: a message of 1073741825 bytes");
    snap!(refused(&to, &message(&Value::Null)), @"push protocol: a message that is not an object");
    assert!(refused(&to, b"\0\0\0\x01{").contains("unreadable message"));
    snap!(refused(&to, &message(&obj([("xin-push", Value::Int(2))]))), @"push protocol: not a version 1 push");
    snap!(refused(&to, &[&hello[..], &hello].concat()), @"push protocol: expected `have?`");

    // Objects.
    snap!(then(&obj([("x", Value::Null)])), @r#"push protocol: unknown message with ["x"]"#);
    snap!(then(&obj([("object", Value::Null)])), @"push protocol: expected an id");
    snap!(then(&obj([("object", Value::id(there))])), @"push protocol: oh_[hash] was not asked for");
    snap!(then(&obj([("object", Value::id(new))])), @"push protocol: expected a manifest");
    let other = ingest(&from, "other");
    snap!(then(&obj([("object", Value::id(new)), ("manifest", manifest(&other))])), @"push protocol: the manifest sent for oh_[hash] describes oh_[hash]");
    let whole = obj([("object", Value::id(new)), ("manifest", manifest(&new))]);
    let content = |data: &[u8]| refused(&to, &[&start[..], &message(&whole), data].concat());
    assert!(content(b"old").contains("does not match the manifest"));
    snap!(content(b"ne"), @"failed to fill whole buffer");
    assert!(!to.has_object(&new));

    // Nix paths.
    let rec = |path: &str| {
        NixImport {
            path: NixPath::new(path).unwrap(),
            nar_hash: "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
            nar_size: 1,
            refs: vec![],
            sigs: vec![],
            mode: ImportMode::Rooted,
        }
        .to_value()
    };
    let unasked = nix.replace("none", "other");
    assert!(then(&obj([("nix", rec(&unasked))])).ends_with("-other was not asked for"));
    assert!(then(&obj([("nix", rec(nix))])).ends_with("expected a manifest or a layout"));
    let both = [
        ("nix", rec(nix)),
        ("manifest", manifest(&new)),
        ("layout", Value::Null),
    ];
    assert!(then(&obj(both)).ends_with("expected a manifest or a layout"));

    // Claims.
    let ih = Ih::new(Digest::of(b"job"));
    let claim = |oh: Oh, recipe: Value| {
        let c = [
            ("ih", Value::id(ih)),
            ("outputs", obj([("out", Value::id(oh))])),
            ("recipe", recipe),
        ];
        obj([("claim", obj(c))])
    };
    snap!(then(&claim(new, Value::Null)), @"push protocol: claim of ih_[hash]: output oh_[hash] is not here");
    snap!(then(&claim(there, obj([("v", Value::Int(1))]))), @"push protocol: the recipe sent for ih_[hash] hashes differently");
    assert!(to.lookup(&ih).unwrap().is_none());
    // Without a recipe or a record it is one.
    let done = message(&obj([("done", Value::Bool(true))]));
    let input = [&start[..], &message(&claim(there, Value::Null)), &done].concat();
    receive(&to, &input[..], std::io::sink()).unwrap();
    assert_eq!(to.lookup(&ih).unwrap().unwrap().outputs["out"], there);
}

/// D-52: a path the sender has as a copy goes as one; a receiver that stops says why, also
/// when the sender only notices that it is gone.
#[test]
fn a_copied_nix_path_is_pushed() {
    let tmp = tempfile::tempdir().unwrap();
    let init = |name: &str| Store::init(&tmp.path().join(name), InitOptions::default()).unwrap();
    let (from, to) = (init("from"), init("to"));
    let dir = tmp.path().join("dir");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("f"), "from Nix").unwrap();
    let path = NixPath::new("/nix/store/00000000000000000000000000000000-copied").unwrap();
    let copy = from.ingest_from(&dir, &[]).unwrap().0;
    from.put_nix_import(&NixImport {
        path: path.clone(),
        nar_hash: from.object_nar_hash(&copy).unwrap(),
        nar_size: 1,
        refs: vec![],
        sigs: vec![],
        mode: ImportMode::Copied(copy),
    })
    .unwrap();
    let st = from.stage().unwrap();
    fs::write(st.payload(), format!("uses {path}\n")).unwrap();
    let scan = ScanSpec {
        nix: [(path.hash_part(), path.clone())].into_iter().collect(),
        ..Default::default()
    };
    let oh = from.commit(&st, &scan).unwrap().oh;
    let job = |job: &str| PushJob {
        job: job.into(),
        ih: Ih::new(Digest::of(job.as_bytes())),
        outputs: [("out".to_owned(), oh)].into(),
    };
    let before = jiff::Timestamp::now().as_millisecond();
    let pushed = push(&from, &to, &[job("a"), job("b")]);
    assert_eq!((pushed.objects, pushed.nix), (1, 1));
    let size = from.tree(&oh).unwrap().total_size() + "from Nix".len() as u64;
    assert_eq!(pushed.bytes, size);
    assert_eq!(pushed.claims.len(), 2);
    assert_eq!(
        to.nix_import(&path).unwrap().unwrap().mode,
        ImportMode::Copied(copy)
    );
    let (_, record) = from.exec_records(&job("a").ih).unwrap().remove(0);
    let Value::Object(record) = record else {
        panic!()
    };
    let Value::Int(start) = record["start_ms"] else {
        panic!()
    };
    assert!(start >= before && start <= jiff::Timestamp::now().as_millisecond());

    // The pipe to the receiver is closed, but it left a message.
    let (r, w) = std::io::pipe().unwrap();
    drop(r);
    let why = message(&obj([("error", Value::str("the disk is full"))]));
    let e = send(&from, &[job("a")], "lab", &why[..], w).unwrap_err();
    snap!(e.to_string(), @"the receiving store: the disk is full");
    // Any other problem of ours stays ours.
    let e = send(&from, &[job("a")], "lab", &why[..0], std::io::sink()).unwrap_err();
    snap!(e.to_string(), @"push protocol: the receiver hung up");
}
