//! Fetch nodes (D-39) without network: `file://` URLs and local git repositories.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use fs_err as fs;
use xin_sandbox::fetch::How;
use xin_sandbox::{FetchError, FetchSpec, Http, Unpack, fetch};
use xin_store::{AsContext, InitOptions, LockFile, Store};

fn store(dir: &Path, name: &str) -> Store {
    Store::init(&dir.join(name), InitOptions::default()).unwrap()
}

fn url_spec(file: &Path, sha256: Option<&str>, unpack: Unpack) -> FetchSpec {
    FetchSpec::Url {
        url: format!("file://{}", file.display()),
        mirrors: vec![],
        sha256: sha256.map(str::to_owned),
        unpack,
        name: None,
        http: Http::default(),
    }
}

#[test]
fn url_tofu_pin_and_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("data.txt");
    fs::write(&file, "version 1\n").unwrap();
    let s = store(tmp.path(), "store");
    let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
    let spec = url_spec(&file, None, Unpack::None);

    let first = fetch(&s, &mut lock, &spec, Some("raw/data")).unwrap();
    assert_eq!(first.how, How::Pinned);
    assert_eq!(
        fs::read_to_string(s.object_path(&first.oh)).unwrap(),
        "version 1\n"
    );
    // sha256("version 1\n")
    assert_eq!(first.pin.len(), 64);
    let entry = lock.get(&spec.lock_key()).unwrap();
    assert!(entry.used_by.contains("raw/data"));

    // Pinned and in the store: no download, even if upstream changed.
    fs::write(&file, "version 2\n").unwrap();
    let again = fetch(&s, &mut lock, &spec, Some("raw/data")).unwrap();
    assert_eq!((again.how, again.oh), (How::Cached, first.oh));

    // A fresh store with the same lock: the download no longer matches the pin.
    let s2 = store(tmp.path(), "store2");
    match fetch(&s2, &mut lock, &spec, None).as_context() {
        Err(FetchError::Mismatch {
            pinned: true,
            expected,
            ..
        }) => assert_eq!(*expected, first.pin),
        other => panic!("{other:?}"),
    }
    // The failed attempt is on record, with curl's log: other content than the pin.
    let ih = first.ih;
    assert!(
        s2.exec_records(&ih)
            .unwrap()
            .iter()
            .any(|(_, r)| r.encode().windows(10).any(|w| w == b"\"mismatch\""))
    );

    // Unpinning re-pins the new content.
    assert_eq!(lock.unpin_job("raw/data"), 1);
    let repinned = fetch(&s2, &mut lock, &spec, Some("raw/data")).unwrap();
    assert_eq!(repinned.how, How::Pinned);
    assert_ne!(repinned.pin, first.pin);
}

/// A pin belongs to the URL it was made for (D-23: the lock key is the spec, URL included):
/// another URL is fetched and pinned anew, and the old pin is used again only for the old URL.
/// A sha256 in the graph is the identity itself (D-17): another URL for it is a cache hit, like
/// a mirror, and nothing is downloaded.
#[test]
fn a_changed_url_is_fetched_again_unless_the_graph_names_the_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a.txt"), tmp.path().join("b.txt"));
    fs::write(&a, "from a\n").unwrap();
    fs::write(&b, "from b\n").unwrap();
    let s = store(tmp.path(), "store");
    let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();

    // Pinned in the lock: the new URL is downloaded and gets its own pin.
    let first = fetch(
        &s,
        &mut lock,
        &url_spec(&a, None, Unpack::None),
        Some("src"),
    )
    .unwrap();
    let moved = fetch(
        &s,
        &mut lock,
        &url_spec(&b, None, Unpack::None),
        Some("src"),
    )
    .unwrap();
    assert_eq!(
        moved.how,
        How::Pinned,
        "a new URL is not answered by the old URL's pin"
    );
    assert_ne!(moved.pin, first.pin);
    assert_eq!(
        fs::read_to_string(s.object_path(&moved.oh)).unwrap(),
        "from b\n"
    );
    assert_eq!(lock.entries().count(), 2, "one pin per URL");
    // Back to the first URL: its own pin, from the store.
    let back = fetch(
        &s,
        &mut lock,
        &url_spec(&a, None, Unpack::None),
        Some("src"),
    )
    .unwrap();
    assert_eq!((back.how, back.oh), (How::Cached, first.oh));

    // The hash in the graph: the content is known, whatever URL serves it now; even one that
    // serves something else, or nothing, isn't asked.
    let sha = first.pin.clone();
    let named = fetch(
        &s,
        &mut lock,
        &url_spec(&b, Some(&sha), Unpack::None),
        Some("src"),
    )
    .unwrap();
    assert_eq!((named.how, named.oh), (How::Cached, first.oh));
    let nowhere = tmp.path().join("gone.txt");
    let named = fetch(
        &s,
        &mut lock,
        &url_spec(&nowhere, Some(&sha), Unpack::None),
        Some("src"),
    )
    .unwrap();
    assert_eq!((named.how, named.oh), (How::Cached, first.oh));
    // Without that content in the store, the URL is asked, and must give the hash's bytes.
    let s2 = store(tmp.path(), "store2");
    match fetch(
        &s2,
        &mut lock,
        &url_spec(&b, Some(&sha), Unpack::None),
        Some("src"),
    )
    .as_context()
    {
        Err(FetchError::Mismatch {
            pinned: false,
            expected,
            ..
        }) => assert_eq!(*expected, sha),
        other => panic!("{other:?}"),
    }
}

#[test]
fn url_mirrors_are_tried_in_order() {
    // D-88: the first URL that downloads; the pin holds for all of them.
    let tmp = tempfile::tempdir().unwrap();
    let gone = tmp.path().join("current/x_1.0.tar.gz");
    let archive = tmp.path().join("archive/x_1.0.tar.gz");
    fs::create_dir_all(archive.parent().unwrap()).unwrap();
    fs::write(&archive, "x 1.0\n").unwrap();
    let s = store(tmp.path(), "store");
    let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
    let mut spec = url_spec(&gone, None, Unpack::None);
    let FetchSpec::Url { mirrors, .. } = &mut spec else {
        unreachable!()
    };
    mirrors.push(format!("file://{}", archive.display()));

    let got = fetch(&s, &mut lock, &spec, Some("src/x")).unwrap();
    assert_eq!(got.how, How::Pinned);
    assert_eq!(
        fs::read_to_string(s.object_path(&got.oh)).unwrap(),
        "x 1.0\n"
    );

    // A mirror with other content is a mismatch, not skipped.
    fs::write(&archive, "tampered\n").unwrap();
    let s2 = store(tmp.path(), "store2");
    assert!(matches!(
        fetch(&s2, &mut lock, &spec, None).as_context(),
        Err(FetchError::Mismatch {
            pinned: true,
            others: true,
            ..
        })
    ));

    // The first URL serves other content, a later one the pinned content: still a
    // mismatch, naming the first; the user takes it out of the list (D-88).
    fs::create_dir_all(gone.parent().unwrap()).unwrap();
    fs::write(&gone, "wrong\n").unwrap();
    fs::write(&archive, "x 1.0\n").unwrap();
    let e = fetch(&s2, &mut lock, &spec, None).unwrap_err();
    assert!(
        matches!(
            e.current_context(),
            FetchError::Mismatch { others: true, .. }
        ),
        "{e:?}"
    );
    let e = e.to_string();
    assert!(
        e.contains(&format!("sha256 of file://{}", gone.display()))
            && e.contains("remove this one")
            && !e.contains("re-pin"),
        "{e}"
    );
    fs::remove_file(&gone).unwrap();

    // None downloads: every URL's failure is named.
    let FetchSpec::Url { mirrors, .. } = &mut spec else {
        unreachable!()
    };
    mirrors[0] = format!("file://{}", tmp.path().join("nowhere").display());
    let e = fetch(&s2, &mut lock, &spec, None).unwrap_err().to_string();
    assert!(
        e.contains("no URL could be downloaded") && e.contains("current") && e.contains("nowhere"),
        "{e}"
    );
}

#[test]
fn url_with_explicit_sha256_and_tar() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src/pkg-1.0");
    fs::create_dir_all(src.join("bin")).unwrap();
    fs::write(src.join("README"), "hi\n").unwrap();
    fs::write(src.join("bin/tool"), "#!/bin/sh\n").unwrap();
    Command::new("chmod")
        .args(["755"])
        .arg(src.join("bin/tool"))
        .status()
        .unwrap();
    let tarball = tmp.path().join("pkg.tar.gz");
    let st = Command::new("tar")
        .arg("-czf")
        .arg(&tarball)
        .arg("-C")
        .arg(tmp.path().join("src"))
        .arg("pkg-1.0")
        .status()
        .unwrap();
    assert!(st.success());
    let s = store(tmp.path(), "store");
    let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();

    // Learn the hash first (TOFU), then use it explicitly with a different URL (mirror).
    let tofu = fetch(
        &s,
        &mut lock,
        &url_spec(&tarball, None, Unpack::Tar { strip: 1 }),
        None,
    )
    .unwrap();
    let dir = s.object_path(&tofu.oh);
    assert_eq!(fs::read_to_string(dir.join("README")).unwrap(), "hi\n");
    assert!(
        fs::metadata(dir.join("bin/tool"))
            .unwrap()
            .permissions()
            .mode()
            & 0o100
            != 0
    );

    let mirror = tmp.path().join("mirror.tar.gz");
    fs::copy(&tarball, &mirror).unwrap();
    let mut empty_lock = LockFile::load(&tmp.path().join("other.lock")).unwrap();
    let pinned = fetch(
        &s,
        &mut empty_lock,
        &url_spec(&mirror, Some(&tofu.pin), Unpack::Tar { strip: 1 }),
        None,
    )
    .unwrap();
    assert_eq!(
        (pinned.how, pinned.oh, pinned.ih),
        (How::Cached, tofu.oh, tofu.ih),
        "same content, other URL: same identity"
    );
    assert_eq!(
        empty_lock.entries().count(),
        0,
        "explicitly pinned fetches don't need the lock"
    );

    let wrong = "0".repeat(64);
    let s2 = store(tmp.path(), "store2");
    assert!(matches!(
        fetch(
            &s2,
            &mut empty_lock,
            &url_spec(&mirror, Some(&wrong), Unpack::Tar { strip: 1 }),
            None
        )
        .as_context(),
        Err(FetchError::Mismatch { pinned: false, .. })
    ));
}

/// A zip archive written with the `zip` crate: (name, contents or symlink target, unix mode).
fn write_zip(path: &Path, entries: &[(&str, &str, u32)]) {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
    for &(name, body, mode) in entries {
        let opts = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(mode);
        if name.ends_with('/') {
            w.add_directory(name, opts).unwrap();
        } else if mode & 0o170000 == 0o120000 {
            w.add_symlink(name, body, opts).unwrap();
        } else {
            w.start_file(name, opts).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
    }
    w.finish().unwrap();
}

/// D-150: each format decompressed, every member of it read.
#[test]
fn url_decompress() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let s = store(tmp.path(), "store");
    let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
    let (a, b) = (b"first member\n".as_slice(), b"second member\n".as_slice());
    let gz = |data: &[u8]| {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    };
    let bz = |data: &[u8]| {
        let mut e = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    };
    let xz = |data: &[u8]| {
        let mut e =
            lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::default()).unwrap();
        e.write_all(data).unwrap();
        e.finish().unwrap()
    };
    let zst = |data: &[u8]| zstd::encode_all(data, 3).unwrap();
    type Encode<'a> = &'a dyn Fn(&[u8]) -> Vec<u8>;
    let cases: [(&str, Encode); 4] = [("gz", &gz), ("bz2", &bz), ("xz", &xz), ("zst", &zst)];
    for (ext, enc) in cases {
        // Two members back to back, as bgzip writes them; the name says nothing about it.
        let file = tmp.path().join(format!("data-{ext}.bin"));
        fs::write(&file, [enc(a), enc(b)].concat()).unwrap();
        let got = fetch(
            &s,
            &mut lock,
            &url_spec(&file, None, Unpack::Decompress),
            None,
        )
        .unwrap();
        let path = s.object_path(&got.oh);
        assert!(path.is_file(), "{ext}");
        assert_eq!(fs::read(&path).unwrap(), [a, b].concat(), "{ext}");

        // The same download, kept as it is, is another object with another identity.
        let raw = fetch(
            &s,
            &mut lock,
            &url_spec(&file, Some(&got.pin), Unpack::None),
            None,
        )
        .unwrap();
        assert_ne!(raw.ih, got.ih, "{ext}");
    }

    // Not compressed: an error that says so.
    let text = tmp.path().join("plain.txt.gz");
    fs::write(&text, "plain text\n").unwrap();
    let e = fetch(
        &s,
        &mut lock,
        &url_spec(&text, None, Unpack::Decompress),
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(
        e.contains("not compressed with gzip, bzip2, xz or zstd"),
        "{e}"
    );

    // Corrupt data after a good header fails, rather than storing what was decoded so far.
    let mut broken = gz(a);
    broken.truncate(broken.len() - 6);
    let broken_file = tmp.path().join("broken.gz");
    fs::write(&broken_file, broken).unwrap();
    let e = fetch(
        &s,
        &mut lock,
        &url_spec(&broken_file, None, Unpack::Decompress),
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("bad gzip data"), "{e}");
}

#[test]
fn url_zip() {
    let tmp = tempfile::tempdir().unwrap();
    let archive = tmp.path().join("pkg.zip");
    write_zip(
        &archive,
        &[
            ("pkg-1.0/", "", 0o755),
            ("pkg-1.0/README", "hi\n", 0o644),
            ("pkg-1.0/bin/tool", "#!/bin/sh\n", 0o755),
            ("pkg-1.0/readme", "README", 0o120777),
        ],
    );
    let s = store(tmp.path(), "store");
    let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
    let got = fetch(
        &s,
        &mut lock,
        &url_spec(&archive, None, Unpack::Zip { strip: 1 }),
        None,
    )
    .unwrap();
    let dir = s.object_path(&got.oh);
    assert_eq!(fs::read_to_string(dir.join("README")).unwrap(), "hi\n");
    assert_eq!(
        fs::read_link(dir.join("readme")).unwrap(),
        Path::new("README")
    );
    let mode = |p: &str| fs::metadata(dir.join(p)).unwrap().permissions().mode();
    assert!(mode("bin/tool") & 0o100 != 0);
    assert!(mode("README") & 0o100 == 0);

    // Unpacked without strip, the same download is other content with another identity.
    let whole = fetch(
        &s,
        &mut lock,
        &url_spec(&archive, Some(&got.pin), Unpack::Zip { strip: 0 }),
        None,
    )
    .unwrap();
    assert_ne!(whole.ih, got.ih);
    assert!(s.object_path(&whole.oh).join("pkg-1.0/bin/tool").is_file());

    // An entry outside the archive's directory is an error, not a file written there.
    let evil = tmp.path().join("evil.zip");
    write_zip(&evil, &[("../escaped", "x", 0o644)]);
    let e = fetch(
        &s,
        &mut lock,
        &url_spec(&evil, None, Unpack::Zip { strip: 0 }),
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("leaves the archive"), "{e}");
    assert!(!tmp.path().join("escaped").exists());

    // Not a zip at all.
    let text = tmp.path().join("text.zip");
    fs::write(&text, "not a zip\n").unwrap();
    let e = fetch(
        &s,
        &mut lock,
        &url_spec(&text, None, Unpack::Zip { strip: 0 }),
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("not a zip archive"), "{e}");
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn git_branch_tofu_and_explicit_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "one"]);
    let c1 = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["tag", "-a", "v1", "-m", "v1"]);

    let s = store(tmp.path(), "store");
    let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
    let url = format!("file://{}", repo.display());
    let branch = FetchSpec::Git {
        url: url.clone(),
        rev: Some("main".into()),
        submodules: false,
        http: Http::default(),
    };
    let f = fetch(&s, &mut lock, &branch, Some("src/lib")).unwrap();
    assert_eq!((f.how, f.pin.as_str()), (How::Pinned, c1.as_str()));
    let dir = s.object_path(&f.oh);
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
    assert!(!dir.join(".git").exists());

    // New upstream commit: the branch stays pinned until updated.
    fs::write(repo.join("a.txt"), "two\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "two"]);
    let c2 = git(&repo, &["rev-parse", "HEAD"]);
    assert_eq!(
        fetch(&s, &mut lock, &branch, Some("src/lib")).unwrap().how,
        How::Cached
    );
    lock.unpin_job("src/lib");
    let f2 = fetch(&s, &mut lock, &branch, Some("src/lib")).unwrap();
    assert_eq!((f2.how, f2.pin.as_str()), (How::Pinned, c2.as_str()));

    // An annotated tag resolves to its commit; an explicit commit needs no lock entry and
    // shares the identity (same commit → same IH, cache hit).
    let tag = FetchSpec::Git {
        url: url.clone(),
        rev: Some("v1".into()),
        submodules: false,
        http: Http::default(),
    };
    let t = fetch(&s, &mut lock, &tag, None).unwrap();
    assert_eq!((t.pin.as_str(), t.oh), (c1.as_str(), f.oh));
    let explicit = FetchSpec::Git {
        url: format!("{url}/"),
        rev: Some(c1.clone()),
        submodules: false,
        http: Http::default(),
    };
    let mut empty = LockFile::load(&tmp.path().join("other.lock")).unwrap();
    let e = fetch(&s, &mut empty, &explicit, None).unwrap();
    assert_eq!((e.how, e.ih), (How::Cached, f.ih));

    // Fetching an explicit commit into a fresh store (full-fetch fallback for file://).
    let s2 = store(tmp.path(), "store2");
    let e2 = fetch(&s2, &mut empty, &explicit, None).unwrap();
    assert_eq!((e2.how, e2.oh), (How::Downloaded, f.oh));
}

/// Serve one HTTP request on a local port: the URL to fetch, and a handle that gives the
/// request's headers (names lowercased).
fn one_request() -> (String, std::thread::JoinHandle<Vec<(String, String)>>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (conn, _) = listener.accept().unwrap();
        let mut headers = Vec::new();
        let mut r = BufReader::new(&conn);
        loop {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            if line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.to_ascii_lowercase(), v.trim().to_owned()));
            }
        }
        (&conn)
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nhi\n")
            .unwrap();
        headers
    });
    (format!("http://127.0.0.1:{port}/x"), server)
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
        .collect()
}

/// Downloads say they are xin: `xin/<version>`, nothing about the user or the machine.
#[test]
fn downloads_say_they_are_xin() {
    let (url, server) = one_request();
    let tmp = tempfile::tempdir().unwrap();
    let s = store(tmp.path(), "store");
    let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
    let spec = FetchSpec::Url {
        url,
        mirrors: vec![],
        sha256: None,
        unpack: Unpack::None,
        name: None,
        http: Http::default(),
    };
    fetch(&s, &mut lock, &spec, None).unwrap();
    let agent = format!("xin/{}", env!("CARGO_PKG_VERSION"));
    assert_eq!(header(&server.join().unwrap(), "user-agent"), [agent]);
}

/// For servers that turn xin away: another user agent and more headers (D-120), which
/// don't change the pin.
#[test]
fn downloads_with_user_agent_and_headers() {
    let (url, server) = one_request();
    let tmp = tempfile::tempdir().unwrap();
    let s = store(tmp.path(), "store");
    let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
    let plain = FetchSpec::Url {
        url,
        mirrors: vec![],
        sha256: None,
        unpack: Unpack::None,
        name: None,
        http: Http::default(),
    };
    let FetchSpec::Url { url, .. } = &plain else {
        unreachable!()
    };
    let spec = FetchSpec::Url {
        url: url.clone(),
        mirrors: vec![],
        sha256: None,
        unpack: Unpack::None,
        name: None,
        http: Http {
            user_agent: Some("Mozilla/5.0 (X11; Linux x86_64)".into()),
            headers: [
                ("Accept".into(), "*/*".into()),
                ("Referer".into(), "https://example.org/".into()),
            ]
            .into(),
        },
    };
    let f = fetch(&s, &mut lock, &spec, None).unwrap();
    let headers = server.join().unwrap();
    assert_eq!(
        header(&headers, "user-agent"),
        ["Mozilla/5.0 (X11; Linux x86_64)"]
    );
    assert_eq!(header(&headers, "accept"), ["*/*"]);
    assert_eq!(header(&headers, "referer"), ["https://example.org/"]);
    // The same pin without them: no download (the server is gone).
    assert_eq!(fetch(&s, &mut lock, &plain, None).unwrap().oh, f.oh);
}

/// git is told the same (D-120).
#[test]
fn git_with_user_agent_and_headers() {
    let agent = format!("xin/{}", env!("CARGO_PKG_VERSION"));
    let own = Http {
        user_agent: Some("Mozilla/5.0".into()),
        headers: [("Referer".into(), "https://example.org/".into())].into(),
    };
    for (http, agent, referer) in [
        (Http::default(), agent.as_str(), &[][..]),
        (own, "Mozilla/5.0", &["https://example.org/"][..]),
    ] {
        let (url, server) = one_request();
        let tmp = tempfile::tempdir().unwrap();
        let s = store(tmp.path(), "store");
        let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
        let spec = FetchSpec::Git {
            url,
            rev: None,
            submodules: false,
            http,
        };
        // No repository: what it asked for is all there is to see.
        assert!(fetch(&s, &mut lock, &spec, None).is_err());
        let headers = server.join().unwrap();
        assert_eq!(header(&headers, "user-agent"), [agent]);
        assert_eq!(header(&headers, "referer"), referer);
    }
}

/// D-182: a file fetched under a name is alone in a directory. The pin is the download's; the
/// file under another name, or bare from before it had one, isn't downloaded again.
#[test]
fn a_file_fetched_under_a_name() {
    use std::os::unix::fs::MetadataExt;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("data.txt");
    fs::write(&file, "version 1\n").unwrap();
    let s = store(tmp.path(), "store");
    let mut lock = LockFile::load(&tmp.path().join("xin.lock")).unwrap();
    let bare = url_spec(&file, None, Unpack::None);
    let named = |n: &str| {
        let mut spec = bare.clone();
        let FetchSpec::Url { name, .. } = &mut spec else {
            unreachable!()
        };
        *name = Some(n.to_owned());
        spec
    };
    let old = fetch(&s, &mut lock, &bare, Some("f")).unwrap();
    let pins = lock.entries().count();

    // Upstream is gone: whatever follows can't be a download.
    fs::remove_file(&file).unwrap();
    let a = fetch(&s, &mut lock, &named("a.txt"), Some("f")).unwrap();
    assert_eq!((a.how, &a.pin), (How::Cached, &old.pin));
    assert_ne!((a.ih, a.oh), (old.ih, old.oh));
    let at = s.object_path(&a.oh).join("a.txt");
    assert_eq!(fs::read_to_string(&at).unwrap(), "version 1\n");
    assert_eq!(
        fs::metadata(&at).unwrap().ino(),
        fs::metadata(s.object_path(&old.oh)).unwrap().ino(),
        "a hard link, not a copy"
    );
    assert_eq!(lock.entries().count(), pins);
    let again = fetch(&s, &mut lock, &named("a.txt"), Some("f")).unwrap();
    assert_eq!((again.how, again.oh), (How::Cached, a.oh));

    // Downloaded under a name, then renamed; and from an attached store, a copy.
    fs::write(&file, "version 1\n").unwrap();
    let s2 = store(tmp.path(), "store2");
    let first = fetch(&s2, &mut lock, &named("a.txt"), Some("f")).unwrap();
    assert_eq!((first.how, first.oh), (How::Downloaded, a.oh));
    fs::remove_file(&file).unwrap();
    let b = fetch(&s2, &mut lock, &named("b.txt"), Some("f")).unwrap();
    assert_eq!(b.how, How::Cached);
    let s3 = store(tmp.path(), "store3");
    let attached = [("lab".to_owned(), s2)];
    let c = xin_sandbox::fetch_from(&s3, &attached, &mut lock, &named("c.txt"), Some("f")).unwrap();
    assert_eq!(c.how, How::Cached);
    assert_eq!(
        fs::read_to_string(s3.object_path(&c.oh).join("c.txt")).unwrap(),
        "version 1\n"
    );
}
