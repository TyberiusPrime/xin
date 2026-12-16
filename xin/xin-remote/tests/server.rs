//! A xin server on a local port and its client: signed lookups, trust, down marks.

#[macro_use]
mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use fs_err as fs;
use xin_remote::{Remote, SecretKey, Server};
use xin_store::{Digest, HashKind, Id, InitOptions, Store, Value};

fn ih(s: &str) -> Id {
    Id::new(HashKind::Ih, Digest::of(s.as_bytes()))
}

#[test]
fn lookups_are_signed_trusted_and_survive_a_dead_server() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::init(&tmp.path().join("store"), InitOptions::default()).unwrap();
    let data = tmp.path().join("data.txt");
    fs::write(&data, "hello\n").unwrap();
    let (oh, _) = store.ingest_from(&data, &[]).unwrap();
    let outputs: BTreeMap<String, Id> = [("out".to_owned(), oh)].into();
    store.claim(&ih("job"), &outputs, None).unwrap();

    let key = SecretKey::generate("lab-1").unwrap();
    let public = key.public();
    let server = Arc::new(Server::bind("127.0.0.1:0", store, key, 2).unwrap());
    let url = format!("http://{}", server.addr().unwrap());
    let running = std::thread::spawn({
        let s = server.clone();
        move || s.run()
    });
    let marks = tmp.path().join("marks");
    let short = std::time::Duration::from_secs(1);
    let remote = Remote::new("lab", &url, vec![public.clone()], &marks).with_lookup_timeout(short);

    let l = remote.lookup_many(&[ih("job"), ih("other")]);
    assert_eq!(l.down, None);
    assert_eq!(l.hits.keys().collect::<Vec<_>>(), [&ih("job")]);
    assert_eq!(
        (&l.hits[&ih("job")].outputs, l.hits[&ih("job")].key.as_str()),
        (&outputs, "lab-1")
    );
    assert_eq!(l.objects[&oh].size, 6);
    assert_eq!(l.objects.len(), 1);

    // Signed by a key we don't trust: a miss, reported.
    let stranger = Remote::new(
        "lab",
        &url,
        vec![SecretKey::generate("lab-1").unwrap().public()],
        &marks,
    );
    let l = stranger.lookup_many(&[ih("job")]);
    assert!(l.hits.is_empty() && l.objects.is_empty());
    assert_eq!(l.untrusted, [ih("job")]);

    // A mark that hasn't expired: a soft miss without asking, although the server is up.
    let mark = |until: i64| {
        let now = jiff::Timestamp::now().as_second();
        fs::create_dir_all(&marks).unwrap();
        let v = Value::object([
            ("v", Value::Int(1)),
            ("until", Value::Int(now + until)),
            ("why", Value::str("test")),
        ]);
        fs::write(remote.mark_path(), v.pretty()).unwrap();
    };
    mark(60);
    let l = remote.lookup_many(&[ih("job")]);
    assert!(l.hits.is_empty());
    assert!(
        l.down
            .as_deref()
            .is_some_and(|w| w.starts_with("test (marked down for")),
        "{l:?}"
    );
    // An expired one is ignored, and a successful lookup removes it.
    mark(-1);
    assert_eq!(remote.lookup_many(&[ih("job")]).hits.len(), 1);
    assert!(!remote.mark_path().exists());

    // Errors are answered as such.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let r = agent
        .post(&format!("{url}/v1/lookup"))
        .send("{\"v\": 2, \"ihs\": []}")
        .unwrap();
    assert_eq!(r.status().as_u16(), 400);
    let mut r = agent.get(&format!("{url}/v1/info")).call().unwrap();
    let Value::Object(info) = Value::decode_lenient(&r.body_mut().read_to_vec().unwrap()).unwrap()
    else {
        panic!()
    };
    assert_eq!(
        info["keys"],
        Value::Array(vec![Value::str(public.to_string())])
    );

    // The server stops answering (the client's kept-alive connection now hangs): the first
    // lookup times out and marks it down for everyone.
    server.stop();
    running.join().unwrap();
    drop(server);
    let l = remote.lookup_many(&[ih("job")]);
    assert!(l.hits.is_empty());
    let first = l.down.expect("down");
    snap!(first, @"http://127.0.0.1:[port]/v1/lookup: timeout: global");
    let t = std::time::Instant::now();
    assert!(remote.mark_path().exists());
    let other_process = Remote::new("lab", &url, vec![public], &marks);
    let again = other_process
        .lookup_many(&[ih("job")])
        .down
        .expect("still down");
    snap!(again, @"http://127.0.0.1:[port]/v1/lookup: timeout: global (marked down for [n]s more)");
    assert!(
        t.elapsed() < std::time::Duration::from_millis(100),
        "no network while marked"
    );
}
