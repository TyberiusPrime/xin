//! A xin server on a local port and its client: signed lookups, trust, down marks.

#[macro_use]
mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use fs_err as fs;
use xin_remote::{Remote, SecretKey, Server};
use xin_store::{Digest, Ih, InitOptions, Oh, Store, Value};

fn ih(s: &str) -> Ih {
    Ih::new(Digest::of(s.as_bytes()))
}

#[test]
fn lookups_are_signed_trusted_and_survive_a_dead_server() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::init(&tmp.path().join("store"), InitOptions::default()).unwrap();
    let data = tmp.path().join("data.txt");
    fs::write(&data, "hello\n").unwrap();
    let (oh, _) = store.ingest_from(&data, &[]).unwrap();
    let outputs: BTreeMap<String, Oh> = [("out".to_owned(), oh)].into();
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

/// D-48, D-49: what the server says to requests it can't answer, and to those at the limits.
#[test]
fn requests_at_and_over_the_limits() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::init(&tmp.path().join("store"), InitOptions::default()).unwrap();
    let [oh, other] = ["hello\n", "other\n"].map(|text| {
        fs::write(tmp.path().join("data"), text).unwrap();
        store.ingest_from(&tmp.path().join("data"), &[]).unwrap().0
    });
    for (job, oh) in [("fine", oh), ("two", oh), ("two", other)] {
        store
            .claim(&ih(job), &[("out".to_owned(), oh)].into(), None)
            .unwrap();
    }
    let key = SecretKey::generate("lab-1").unwrap();
    let public = key.public();
    let server = Arc::new(Server::bind("127.0.0.1:0", store, key, 2).unwrap());
    let url = format!("http://{}", server.addr().unwrap());
    std::thread::spawn({
        let s = server.clone();
        move || s.run()
    });
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let read = |r: Result<ureq::http::Response<ureq::Body>, ureq::Error>| {
        let mut r = r.unwrap();
        let text = r.body_mut().read_to_vec().unwrap();
        (r.status().as_u16(), String::from_utf8(text).unwrap())
    };
    let get = |path: &str| read(agent.get(&format!("{url}{path}")).call());
    let post = |path: &str, body: &str| read(agent.post(&format!("{url}{path}")).send(body));

    let content = format!("/v1/o/{oh}");
    assert_eq!(get(&content), (200, "hello\n".into()));
    assert_eq!(get(&format!("{content}?offset=4")), (200, "o\n".into()));
    assert_eq!(get(&format!("{content}?offset=6")), (200, String::new()));
    let fails = |(status, text): (u16, String), expected: u16, why: &str| {
        assert!(status == expected && text.contains(why), "{status} {text}");
    };
    fails(
        get(&format!("{content}?offset=7")),
        416,
        "beyond the end (6)",
    );
    fails(get(&format!("{content}?offset=x")), 400, "bad offset");
    fails(get(&format!("{content}?from=1")), 400, "unknown parameter");
    fails(get("/v1/o/x"), 400, "error");
    fails(
        get(&format!("/v1/m/{}", Oh::new(Digest::of(b"no")))),
        404,
        "no object",
    );
    fails(post(&content, ""), 405, "method not allowed");
    fails(get("/v1/lookup"), 405, "method not allowed");
    fails(post("/v1/info", ""), 405, "method not allowed");
    fails(get("/v2"), 404, "no such endpoint");

    let ask = |n: usize| {
        let ihs = vec![Value::id(ih("fine")); n];
        let v = Value::object([("v", Value::Int(1)), ("ihs", Value::Array(ihs))]);
        post("/v1/lookup", &String::from_utf8(v.pretty()).unwrap())
    };
    assert_eq!(ask(10_000).0, 200);
    fails(ask(10_001), 400, "at most 10000 ihs");
    fails(post("/v1/lookup", "[]"), 400, "expected an object");
    fails(
        post("/v1/lookup", &" ".repeat((64 << 20) + 1)),
        413,
        "request too big",
    );
    fails(
        post("/v1/lookup", "{}"),
        400,
        "unsupported protocol version",
    );

    // A job with two results says so.
    let marks = tmp.path().join("marks");
    let remote = Remote::new("lab", &url, vec![public], &marks);
    let hits = remote.lookup_many(&[ih("fine"), ih("two")]).hits;
    assert_eq!(
        (hits[&ih("fine")].conflicted, hits[&ih("two")].conflicted),
        (false, true)
    );

    // The server's reason is in the client's.
    let wrong = Remote::new("lab", &format!("{url}/v2"), vec![], &marks);
    let down = wrong.lookup_many(&[ih("fine")]).down.unwrap();
    assert!(
        down.ends_with("status 404 no such endpoint: /v2/v1/lookup"),
        "{down}"
    );
    // A mark without a reason, or with an odd one, counts too.
    let until = Value::Int(jiff::Timestamp::now().as_second() + 60);
    for why in [None, Some(Value::Int(1))] {
        let mut m = BTreeMap::from([("until".to_owned(), until.clone())]);
        m.extend(why.map(|w| ("why".to_owned(), w)));
        fs::write(remote.mark_path(), Value::Object(m).pretty()).unwrap();
        let down = remote.down().unwrap();
        assert!(down.starts_with("unknown (marked down for"), "{down}");
    }
    server.stop();
}

/// Every connection of a burst is answered while all of them stay open: none waits for another
/// client to leave.
#[test]
fn connections_that_arrive_together_are_all_answered() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;
    const CLIENTS: usize = 64;

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::init(&tmp.path().join("store"), InitOptions::default()).unwrap();
    let key = SecretKey::generate("lab-1").unwrap();
    let server = Arc::new(Server::bind("127.0.0.1:0", store, key, 2).unwrap());
    let addr = server.addr().unwrap();
    let running = std::thread::spawn({
        let s = server.clone();
        move || s.run()
    });

    let together = std::sync::Barrier::new(CLIENTS);
    // The connections, so that they stay open until all are judged. No panic in a thread.
    let got: Vec<std::io::Result<(TcpStream, String)>> = std::thread::scope(|s| {
        let clients: Vec<_> = (0..CLIENTS)
            .map(|_| {
                s.spawn(|| {
                    together.wait();
                    let mut c = TcpStream::connect(addr)?;
                    c.set_read_timeout(Some(Duration::from_secs(5)))?;
                    c.write_all(b"GET /nothing HTTP/1.1\r\nHost: xin\r\n\r\n")?;
                    let mut start = [0; 12];
                    c.read_exact(&mut start)?;
                    Ok((c, String::from_utf8_lossy(&start).into_owned()))
                })
            })
            .collect();
        clients.into_iter().map(|c| c.join().unwrap()).collect()
    });
    let answered = got
        .iter()
        .filter(|r| r.as_ref().is_ok_and(|(_, a)| a == "HTTP/1.1 404"))
        .count();
    let other = got.iter().find_map(|r| match r {
        Ok((_, a)) if a == "HTTP/1.1 404" => None,
        Ok((_, a)) => Some(a.clone()),
        Err(e) => Some(e.to_string()),
    });
    drop(got);
    server.stop();
    running.join().unwrap();
    assert_eq!((answered, other), (CLIENTS, None));
}
