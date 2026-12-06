//! Downloading objects from a xin server (D-49): references first, verified, resumed
//! after a cut connection.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fs_err as fs;
use xin_remote::{FetchError, Remote, SecretKey, Server};
use xin_store::{InitOptions, ScanSpec, Store};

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
            let (mut c_read, mut u_write) = (client.try_clone().unwrap(), upstream.try_clone().unwrap());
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

#[test]
fn objects_download_with_their_references_and_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let served = Store::init(&tmp.path().join("served"), InitOptions::default()).unwrap();
    // A: a directory with a big file; B: references A.
    let a_dir = tmp.path().join("a");
    fs::create_dir_all(a_dir.join("sub")).unwrap();
    // Incompressible (xorshift), so that the stream is still cut after 1 MB with zstd.
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let noise: Vec<u8> = (0..3_000_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    fs::write(a_dir.join("sub/big"), noise).unwrap();
    // And a file zstd shrinks a lot.
    fs::write(a_dir.join("text"), "chr1\t1000\t2000\tgene\n".repeat(50_000)).unwrap();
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
    assert_eq!(fs::read(local.object_path(&a).join("sub/big")).unwrap().len(), 3_000_000);
    assert!(!remote.mark_path().exists());
    // Again: nothing to do.
    assert_eq!(remote.fetch_closure(&local, [b]).unwrap().objects, 0);

    // A server whose object was corrupted on disk: caught at the file.
    let direct_remote = Remote::new("lab", &format!("http://{direct}"), vec![], &marks);
    // Objects are read-only (D-26): make the file writable to damage it.
    let rel = local.object_path(&a).strip_prefix(local.root()).unwrap().to_owned();
    let big = tmp.path().join("served").join(rel).join("sub/big");
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(big.parent().unwrap(), std::fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&big, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut data = fs::read(&big).unwrap();
    data[2_000_000] ^= 1;
    fs::write(&big, data).unwrap();
    let other = Store::init(&tmp.path().join("other"), InitOptions::default()).unwrap();
    let e = direct_remote.fetch_closure(&other, [a]).unwrap_err();
    assert!(matches!(e, FetchError::Archive(_)) && e.to_string().contains("sub/big: content does not match"), "{e}");
    assert!(!other.has_object(&a));

    // Unknown objects: the server says 404, which marks it down like any failure.
    let missing = xin_store::Id::new(xin_store::HashKind::Oh, xin_store::Digest::of(b"x"));
    assert!(matches!(direct_remote.fetch_closure(&other, [missing]), Err(FetchError::Remote { .. })));
    server.stop();
}
