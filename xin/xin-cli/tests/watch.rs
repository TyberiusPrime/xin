//! `xin watch` through the `xin` binary: what wakes it.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available. Fetches are offline (`file://`), but need `curl`.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use common::{XIN, xin};
use fs_err as fs;

/// `xin watch` in `dir`, its output's lines (stdout and stderr) arriving on a channel.
struct Watching {
    child: Child,
    lines: mpsc::Receiver<String>,
    seen: Vec<String>,
}

impl Watching {
    fn start(dir: &std::path::Path) -> Self {
        let mut child = Command::new(XIN)
            .args(["--no-status", "watch"])
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (tx, lines) = mpsc::channel();
        for r in [Box::new(child.stdout.take().unwrap()) as Box<dyn std::io::Read + Send>, Box::new(child.stderr.take().unwrap())] {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for l in BufReader::new(r).lines().map_while(Result::ok) {
                    let _ = tx.send(l);
                }
            });
        }
        Watching { child, lines, seen: Vec::new() }
    }

    /// Wait for a line containing `what`; panics with all output after `secs`.
    fn until(&mut self, what: &str, secs: u64) -> String {
        let end = std::time::Instant::now() + Duration::from_secs(secs);
        loop {
            let left = end.saturating_duration_since(std::time::Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(l) => {
                    self.seen.push(l.clone());
                    if l.contains(what) {
                        return l;
                    }
                }
                Err(_) => panic!("no line with {what:?} in {secs}s:\n{}", self.seen.join("\n")),
            }
        }
    }

    /// The lines that arrive within `ms` (nothing expected).
    fn quiet(&mut self, ms: u64) -> Vec<String> {
        let end = std::time::Instant::now() + Duration::from_millis(ms);
        let mut got = Vec::new();
        while let Ok(l) = self.lines.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
            self.seen.push(l.clone());
            got.push(l);
        }
        got
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// D-108: `xin lock update` is a change: the jobs whose pins it removed are evaluated anew,
/// and their new pins stay in `xin.lock`. xin's own saves of the lock don't wake it.
#[test]
fn a_lock_update_is_a_new_version() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let up = dir.join("upstream.txt");
    fs::write(&up, "first\n").unwrap();
    fs::write(
        dir.join("xin.json"),
        format!(r#"{{"xin": 1, "nodes": {{"dl": {{"kind": "fetch", "drv": {{"url": "file://{}"}}}}}}}}"#, up.display()),
    )
    .unwrap();
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);
    // Its own pin, written at the end of the version, is no change.
    let woke = w.quiet(1500);
    assert!(!woke.iter().any(|l| l.contains("new version")), "{woke:?}");
    let pinned = fs::read_to_string(dir.join("xin.lock")).unwrap();

    fs::write(&up, "second\n").unwrap();
    let o = xin(dir, &["lock", "update", "dl"]);
    assert!(o.status.success());
    let line = w.until("new version", 10);
    assert!(line.contains("xin.lock changed for dl"), "{line}");
    w.until("--- graph done", 60);
    assert_eq!(fs::read_to_string(dir.join("xin-results/dl")).unwrap(), "second\n");
    let repinned = fs::read_to_string(dir.join("xin.lock")).unwrap();
    assert!(repinned.contains("\"dl\"") && repinned != pinned, "{repinned}");
}
