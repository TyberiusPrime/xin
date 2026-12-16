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
    Digest, HashKind, Id, ImportMode, InitOptions, NixImport, NixPath, ScanSpec, Store, Value,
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
    let ih = Id::new(HashKind::Ih, Digest::of(b"job"));
    let outputs: BTreeMap<String, Id> = [("out".to_owned(), b)].into();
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
    let gone = Id::new(HashKind::Oh, Digest::of(b"gone"));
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
