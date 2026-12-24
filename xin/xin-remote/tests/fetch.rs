//! Downloading objects from a xin server (D-49): references first, verified, resumed
//! after a cut connection.

#[macro_use]
mod common;

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use fs_err as fs;
use xin_remote::{FetchError, Remote, SecretKey, Server};
use xin_store::{AsContext, InitOptions, Oh, ScanSpec, Store};

/// Forwards connections to `to`; the first response that passes `cut_after` bytes is cut
/// there (once).
fn flaky_proxy(to: std::net::SocketAddr, cut_after: usize) -> std::net::SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let cut = Arc::new(AtomicBool::new(false));
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(client) = c else { break };
            let upstream = TcpStream::connect(to).unwrap();
            let (mut c_read, mut u_write) =
                (client.try_clone().unwrap(), upstream.try_clone().unwrap());
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut c_read, &mut u_write);
            });
            let cut = cut.clone();
            std::thread::spawn(move || {
                let (mut u_read, mut c_write) = (upstream, client);
                let mut buf = [0u8; 8192];
                let mut sent = 0;
                loop {
                    let n = match u_read.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    if sent + n > cut_after && !cut.swap(true, Ordering::SeqCst) {
                        let _ = c_write.write_all(&buf[..cut_after - sent]);
                        break;
                    }
                    if c_write.write_all(&buf[..n]).is_err() {
                        break;
                    }
                    sent += n;
                }
                let _ = c_write.shutdown(Shutdown::Both);
                let _ = u_read.shutdown(Shutdown::Both);
            });
        }
    });
    addr
}

/// Forwards connections to `to` until `die_after` bytes went back in all, then cuts and
/// closes every connection at once: a server that went away mid-download.
fn dying_proxy(to: std::net::SocketAddr, die_after: usize) -> std::net::SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let sent = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut client) = c else { break };
            if sent.load(Ordering::SeqCst) >= die_after {
                let _ = client.shutdown(Shutdown::Both);
                continue;
            }
            let mut upstream = TcpStream::connect(to).unwrap();
            let (mut c_read, mut u_write) =
                (client.try_clone().unwrap(), upstream.try_clone().unwrap());
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut c_read, &mut u_write);
            });
            let sent = sent.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    let n = match upstream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let before = sent.fetch_add(n, Ordering::SeqCst);
                    let n = n.min(die_after.saturating_sub(before));
                    if n == 0 || client.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                let _ = client.shutdown(Shutdown::Both);
                let _ = upstream.shutdown(Shutdown::Both);
            });
        }
    });
    addr
}

fn noise(n: usize) -> Vec<u8> {
    let mut x = 0x2545_f491_4f6c_dd1du64;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

#[test]
fn a_new_process_resumes_a_broken_download() {
    let tmp = tempfile::tempdir().unwrap();
    let served = Store::init(&tmp.path().join("served"), InitOptions::default()).unwrap();
    let dir = tmp.path().join("a");
    fs::create_dir_all(dir.join("sub")).unwrap();
    fs::write(dir.join("first"), "1").unwrap();
    fs::write(dir.join("sub/big"), noise(2_000_000)).unwrap();
    let (a, _) = served.ingest_from(&dir, &[]).unwrap();
    let server = Arc::new(
        Server::bind(
            "127.0.0.1:0",
            served,
            SecretKey::generate("lab-1").unwrap(),
            4,
        )
        .unwrap(),
    );
    let direct = server.addr().unwrap();
    std::thread::spawn({
        let s = server.clone();
        move || s.run()
    });
    let marks = tmp.path().join("marks");
    let local = Store::init(&tmp.path().join("local"), InitOptions::default()).unwrap();

    // The server goes away after about a megabyte: the download fails, what came stays.
    let dying = Remote::new(
        "lab",
        &format!("http://{}", dying_proxy(direct, 1_000_000)),
        vec![],
        &marks,
    );
    assert!(matches!(
        dying.fetch_closure(&local, [a]).as_context(),
        Err(FetchError::Remote { .. })
    ));
    assert!(!local.has_object(&a));
    let partial = local.root().join("cache/partial").join(a.digest.to_hex());
    let kept = fs::metadata(partial.join("sub/big")).unwrap().len();
    assert!(kept > 500_000, "{kept}");

    // The next process (here: another client, the same store) goes on from there.
    let remote = Remote::new("lab", &format!("http://{direct}"), vec![], &marks);
    let got = remote.fetch_closure(&local, [a]).unwrap();
    assert_eq!((got.objects, got.resumed), (1, 1), "{got:?}");
    assert!(
        got.received < 2_000_001 - kept + 50_000,
        "only the rest came: {got:?}"
    );
    assert!(local.has_object(&a));
    assert!(
        !partial.exists()
            && !local
                .root()
                .join(format!("cache/partial/{}.lock", a.digest.to_hex()))
                .exists()
    );

    // Leftovers nobody works on go with `xin store gc`.
    let p = local.partial(&a).unwrap();
    fs::write(p.payload(), "half").unwrap();
    drop(p);
    assert_eq!(local.clear_partials().unwrap(), 1);
    assert!(!partial.exists());
    server.stop();
}

#[test]
fn objects_download_with_their_references_and_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let served = Store::init(&tmp.path().join("served"), InitOptions::default()).unwrap();
    // A: a directory with a big file; B: references A.
    let a_dir = tmp.path().join("a");
    fs::create_dir_all(a_dir.join("sub")).unwrap();
    // Incompressible, so that the stream is still cut after 1 MB with zstd.
    fs::write(a_dir.join("sub/big"), noise(3_000_000)).unwrap();
    // And a file zstd shrinks a lot.
    fs::write(
        a_dir.join("text"),
        "chr1\t1000\t2000\tgene\n".repeat(50_000),
    )
    .unwrap();
    fs::write(a_dir.join("small"), "s").unwrap();
    let (a, _) = served.ingest_from(&a_dir, &[]).unwrap();
    let st = served.stage().unwrap();
    fs::write(st.payload(), format!("uses {}\n", a.digest.to_hex())).unwrap();
    let scan = ScanSpec {
        candidates: [a.digest].into(),
        nix: Default::default(),
        forbidden: vec![],
    };
    let b = served.commit(&st, &scan).unwrap().oh;
    assert_eq!(served.refs(&b).unwrap(), [a]);

    let key = SecretKey::generate("lab-1").unwrap();
    let server = Arc::new(Server::bind("127.0.0.1:0", served, key, 4).unwrap());
    let direct = server.addr().unwrap();
    std::thread::spawn({
        let s = server.clone();
        move || s.run()
    });
    let proxy = flaky_proxy(direct, 1_000_000);
    let marks = tmp.path().join("marks");
    let remote = Remote::new("lab", &format!("http://{proxy}"), vec![], &marks);

    let local = Store::init(&tmp.path().join("local"), InitOptions::default()).unwrap();
    let got = remote.fetch_closure(&local, [b]).unwrap();
    assert_eq!((got.objects, got.resumed), (2, 1), "{got:?}");
    assert_eq!(got.bytes, 3_000_001 + 1_000_000 + 70);
    // Compressed on the wire (D-51): the megabyte of text shrinks, the noise doesn't.
    assert!(got.received < 3_300_000, "{got:?}");
    assert!(local.has_object(&a) && local.has_object(&b));
    assert_eq!(local.refs(&b).unwrap(), [a]);
    assert_eq!(
        fs::read(local.object_path(&a).join("sub/big"))
            .unwrap()
            .len(),
        3_000_000
    );
    assert!(!remote.mark_path().exists());
    // Again: nothing to do.
    assert_eq!(remote.fetch_closure(&local, [b]).unwrap().objects, 0);

    // A server whose object was corrupted on disk: caught at the file.
    let direct_remote = Remote::new("lab", &format!("http://{direct}"), vec![], &marks);
    // Objects are read-only (D-26): make the file writable to damage it.
    let rel = local
        .object_path(&a)
        .strip_prefix(local.root())
        .unwrap()
        .to_owned();
    let big = tmp.path().join("served").join(rel).join("sub/big");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        big.parent().unwrap(),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    fs::set_permissions(&big, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut data = fs::read(&big).unwrap();
    data[2_000_000] ^= 1;
    fs::write(&big, data).unwrap();
    let other = Store::init(&tmp.path().join("other"), InitOptions::default()).unwrap();
    let e = direct_remote.fetch_closure(&other, [a]).unwrap_err();
    assert!(matches!(e.current_context(), FetchError::Archive(_)), "{e}");
    snap!(e.to_string(), @"sub/big: content does not match the manifest (hash)");
    assert!(!other.has_object(&a));

    // Unknown objects: the server says 404.
    let missing = Oh::new(xin_store::Digest::of(b"x"));
    assert!(matches!(
        direct_remote.fetch_closure(&other, [missing]).as_context(),
        Err(FetchError::Remote { .. })
    ));
    server.stop();
}

/// D-47: an object the server doesn't have (any more: its GC ran since the lookup) is a miss.
/// The server isn't down: it goes on being asked for others.
#[test]
fn a_missing_object_does_not_mark_the_server_down() {
    let tmp = tempfile::tempdir().unwrap();
    let served = Store::init(&tmp.path().join("served"), InitOptions::default()).unwrap();
    let file = tmp.path().join("file");
    fs::write(&file, "x").unwrap();
    let (oh, _) = served.ingest_from(&file, &[]).unwrap();
    let key = SecretKey::generate("lab-1").unwrap();
    let server = Arc::new(Server::bind("127.0.0.1:0", served, key, 4).unwrap());
    std::thread::spawn({
        let s = server.clone();
        move || s.run()
    });
    let url = format!("http://{}", server.addr().unwrap());
    let remote = Remote::new("lab", &url, vec![], &tmp.path().join("marks"));
    let local = Store::init(&tmp.path().join("local"), InitOptions::default()).unwrap();
    let missing = Oh::new(xin_store::Digest::of(b"x"));
    let e = remote.fetch_closure(&local, [missing]).unwrap_err();
    snap!(e.to_string(), @"remote lab: http://127.0.0.1:[port]/v1/m/oh_[hash]: status 404");
    assert_eq!(remote.down(), None);
    assert_eq!(remote.fetch_closure(&local, [oh]).unwrap().objects, 1);
    server.stop();
}

/// A server that has `manifest` for every object, and answers a request for content with what
/// `content` gives for its number: a status, the length it promises, and the bytes it sends.
fn odd_server(
    manifest: Vec<u8>,
    content: impl Fn(usize) -> (&'static str, usize, Vec<u8>) + Send + 'static,
) -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let n = asked.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut c = c.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut b = [0];
                c.read_exact(&mut b).unwrap();
                head.push(b[0]);
            }
            let (status, len, body) = if head.starts_with(b"GET /v1/m/") {
                ("200 OK", manifest.len(), manifest.clone())
            } else {
                content(n.fetch_add(1, Ordering::SeqCst))
            };
            let head =
                format!("HTTP/1.1 {status}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n");
            c.write_all(head.as_bytes()).unwrap();
            c.write_all(&body).unwrap();
        }
    });
    (url, asked)
}

/// A store with a file of `data`, and its manifest as a server sends it.
fn one_file(dir: &std::path::Path, data: &str) -> (Oh, Vec<u8>) {
    let served = Store::init(&dir.join("served"), InitOptions::default()).unwrap();
    fs::write(dir.join("file"), data).unwrap();
    let (oh, _) = served.ingest_from(&dir.join("file"), &[]).unwrap();
    let manifest = xin_store::Value::Object(served.wire_manifest(&oh).unwrap());
    (oh, manifest.pretty())
}

/// The same when it goes between the manifest and the content. Any other failure marks it.
#[test]
fn content_that_is_gone_does_not_mark_the_server_down() {
    let tmp = tempfile::tempdir().unwrap();
    let (oh, manifest) = one_file(tmp.path(), "x");
    for (status, down) in [
        ("404 Not Found", false),
        ("500 Internal Server Error", true),
    ] {
        let (url, asked) = odd_server(manifest.clone(), move |_| (status, 2, b"{}".to_vec()));
        let remote = Remote::new("lab", &url, vec![], &tmp.path().join("marks"));
        let local = Store::init(&tmp.path().join(status), InitOptions::default()).unwrap();
        let e = remote.fetch_closure(&local, [oh]).unwrap_err().to_string();
        assert!(e.ends_with(&format!("status {}", &status[..3])), "{e}");
        assert_eq!(remote.down().is_some(), down, "{status}");
        assert_eq!(asked.load(Ordering::SeqCst), 1, "no progress, no retry");
    }
}

/// D-49: a stream that breaks is resumed as long as it gets on, but not forever.
#[test]
fn a_stream_that_keeps_breaking_is_given_up() {
    let tmp = tempfile::tempdir().unwrap();
    let (oh, manifest) = one_file(tmp.path(), "0123456789");
    // One byte per connection.
    let byte = |n: usize| ("200 OK", 10 - n, vec![b'0' + n as u8]);
    let (url, asked) = odd_server(manifest, byte);
    let marks = tmp.path().join("marks");
    let remote = Remote::new("lab", &url, vec![], &marks);
    let local = Store::init(&tmp.path().join("local"), InitOptions::default()).unwrap();
    let e = remote.fetch_closure(&local, [oh]).unwrap_err();
    assert!(
        matches!(e.current_context(), FetchError::Remote { .. }),
        "{e}"
    );
    assert_eq!(asked.load(Ordering::SeqCst), 6, "5 resumes");
    // It counts as down for 5 minutes.
    let down = remote.down().unwrap();
    let left = down
        .rsplit_once(" for ")
        .unwrap()
        .1
        .split_once('s')
        .unwrap();
    assert!((290..=300).contains(&left.0.parse().unwrap()), "{down}");
    assert!(remote.fetch_closure(&local, [oh]).is_err());
    assert_eq!(asked.load(Ordering::SeqCst), 6, "not asked while down");
    // Then it goes on where it was.
    fs::remove_file(remote.mark_path()).unwrap();
    let got = remote.fetch_closure(&local, [oh]).unwrap();
    assert_eq!((got.objects, got.bytes, got.received), (1, 10, 4));
    assert_eq!(got.resumed, 4, "once for what was there, and 3 times");
}

/// D-49: the Nix paths an object references must be here.
#[test]
fn an_object_whose_nix_paths_are_not_here_is_not_fetched() {
    let tmp = tempfile::tempdir().unwrap();
    let (oh, manifest) = one_file(tmp.path(), "x");
    let nix = "/nix/store/00000000000000000000000000000000-none";
    let xin_store::Value::Object(mut m) = xin_store::Value::decode_lenient(&manifest).unwrap()
    else {
        panic!()
    };
    let refs = vec![xin_store::Value::str(nix)];
    m.insert("nix_refs".into(), xin_store::Value::Array(refs));
    let manifest = xin_store::Value::Object(m).pretty();
    let (url, asked) = odd_server(manifest, |_| ("200 OK", 1, b"x".to_vec()));
    let remote = Remote::new("lab", &url, vec![], &tmp.path().join("marks"));
    let local = Store::init(&tmp.path().join("local"), InitOptions::default()).unwrap();
    let e = remote.fetch_closure(&local, [oh]).unwrap_err();
    match e.current_context() {
        FetchError::MissingNix { paths, .. } => assert_eq!(paths[0].as_str(), nix),
        _ => panic!("{e}"),
    }
    assert_eq!(asked.load(Ordering::SeqCst), 0);
    assert_eq!(remote.down(), None);
}
