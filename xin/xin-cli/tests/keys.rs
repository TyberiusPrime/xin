//! The keys of `xin watch` on a terminal: what each says and does, and that the terminal gets
//! its settings back.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::{XIN, project};
use fs_err as fs;

/// `xin` in the foreground of a terminal of its own.
struct Terminal {
    child: Child,
    ours: std::fs::File,
    /// Kept open: the settings are its, and reading `ours` fails once nobody has it.
    theirs: OwnedFd,
    output: mpsc::Receiver<Vec<u8>>,
    seen: String,
    /// How much of `seen` an earlier `until` consumed.
    at: usize,
}

impl Terminal {
    fn start(dir: &std::path::Path, args: &[&str]) -> Terminal {
        Terminal::of(dir, args, (40, 200), "xterm")
    }

    /// One of `rows` and `cols`, and what `TERM` says it is.
    fn of(dir: &std::path::Path, args: &[&str], (rows, cols): (u16, u16), term: &str) -> Terminal {
        let (mut a, mut b) = (0, 0);
        let size = Terminal::size(rows, cols);
        // SAFETY: openpty(3) writes the two descriptors, which are ours from then on.
        let (ours, theirs) = unsafe {
            let r = libc::openpty(
                &mut a,
                &mut b,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size,
            );
            assert_eq!(r, 0, "openpty: {}", std::io::Error::last_os_error());
            libc::fcntl(a, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(b, libc::F_SETFD, libc::FD_CLOEXEC);
            (std::fs::File::from_raw_fd(a), OwnedFd::from_raw_fd(b))
        };
        let mut cmd = Command::new(XIN);
        cmd.args(args)
            .current_dir(dir)
            .env("TERM", term)
            .stdin(theirs.try_clone().unwrap())
            .stdout(theirs.try_clone().unwrap())
            .stderr(theirs.try_clone().unwrap());
        // SAFETY: only async-signal-safe calls: a session of its own, with the terminal.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().unwrap();
        let (tx, output) = mpsc::channel();
        let mut from = ours.try_clone().unwrap();
        std::thread::spawn(move || {
            let mut b = [0u8; 4096];
            while let Ok(n @ 1..) = from.read(&mut b) {
                if tx.send(b[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Terminal {
            child,
            ours,
            theirs,
            output,
            seen: String::new(),
            at: 0,
        }
    }

    fn size(ws_row: u16, ws_col: u16) -> libc::winsize {
        libc::winsize {
            ws_row,
            ws_col,
            ws_xpixel: 0,
            ws_ypixel: 0,
        }
    }

    fn resize(&self, rows: u16, cols: u16) {
        let size = Terminal::size(rows, cols);
        // SAFETY: the terminal is open, and TIOCSWINSZ only reads the size.
        let r = unsafe { libc::ioctl(self.theirs.as_raw_fd(), libc::TIOCSWINSZ, &size) };
        assert_eq!(r, 0);
    }

    fn press(&mut self, keys: &str) {
        self.ours.write_all(keys.as_bytes()).unwrap();
    }

    /// Wait for `what`, after what the last call found.
    fn until(&mut self, what: &str) {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(i) = self.seen[self.at..].find(what) {
                self.at += i + what.len();
                return;
            }
            match self
                .output
                .recv_timeout(end.saturating_duration_since(Instant::now()))
            {
                Ok(b) => self.seen.push_str(&String::from_utf8_lossy(&b)),
                Err(_) => panic!("no {what:?} after:\n{}", self.seen),
            }
        }
    }

    /// Wait for all of `these`, in any order, after what the last call found.
    fn until_all(&mut self, these: &[&str]) {
        let from = self.at;
        let mut end = from;
        for what in these {
            self.at = from;
            self.until(what);
            end = end.max(self.at);
        }
        self.at = end;
    }

    /// Whether the terminal echoes and hands over whole lines, as a shell expects.
    fn cooked(&self) -> bool {
        // SAFETY: termios is plain data, filled in by tcgetattr(3).
        let t = unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            assert_eq!(libc::tcgetattr(self.theirs.as_raw_fd(), &mut t), 0);
            t
        };
        let both = libc::ICANON | libc::ECHO;
        t.c_lflag & both == both
    }

    fn exit_code(&mut self) -> Option<i32> {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            if let Some(s) = self.child.try_wait().unwrap() {
                return s.code();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("it doesn't end:\n{}", self.seen);
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn keys_while_watching() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[("bad", "r1", "exit 3"), ("good", "r2", "echo > f")]);
    let mut t = Terminal::start(dir, &["watch"]);
    t.until("q: finish, then exit");
    assert!(!t.cooked());
    // (The status line can say so before the first build starts.)
    t.until("--- graph done");
    t.until("watching for changes");

    t.press("\n");
    t.until("nothing is running: ");
    t.until("1 failed");
    t.press("f");
    t.until("failed: 1 job(s)");
    t.until("bad: exit code 3");
    t.until("logs: \"xin job log ");
    t.press("?");
    t.until("--- keys");
    t.until("keep watching)");
    // An arrow key is none of ours, and says nothing.
    t.press("\x1b[A");
    std::thread::sleep(Duration::from_millis(300));
    t.press("z");
    t.until("--- key 'z': nothing");
    assert!(!t.seen.contains("key '['"), "{}", t.seen);

    // Between versions `x` and `q` have nothing to finish: x is about the next one.
    t.press("x");
    t.until("--- x: finishing the jobs running now");
    t.press("x");
    t.until("--- x off: ");

    // A version whose job runs until it is let go.
    let slow = "while [ ! -e $in_r/go ] && [ $((n+=1)) -lt 40 ]; do sleep 0.25; done; echo > f";
    project(dir, &[("slow", "r1", slow), ("after", "r2", "echo > f")]);
    t.until("changed");
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        t.press("\n");
        t.until("--- ");
        std::thread::sleep(Duration::from_millis(200));
        t.press("?");
        t.until("--- keys");
        if t.seen[..t.at].contains("▸ slow") {
            break;
        }
        assert!(Instant::now() < end, "{}", t.seen);
    }
    t.press("x");
    t.until("then waiting for the next change (x again: carry on)");
    t.press("q");
    t.until("--- q: finishing the jobs running now, then exiting");
    t.press("x");
    t.until("--- x off: starting new jobs again");
    t.press("q");
    t.until("--- q off: watching for changes after this version");
    t.press("q");
    t.until("--- q: finishing this version, then exiting");
    assert_eq!(t.exit_code(), Some(0), "{}", t.seen);
    assert!(t.cooked(), "the terminal is as it was");
    assert!(fs::read(dir.join("results/slow/f")).is_ok());
}

/// Killed by a signal, xin gives the terminal back too.
#[test]
fn an_interrupt_gives_the_terminal_back() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    project(tmp.path(), &[("good", "r2", "echo > f")]);
    let mut t = Terminal::start(tmp.path(), &["watch"]);
    t.until("watching for changes");
    assert!(!t.cooked());
    t.press("\x03");
    t.exit_code();
    assert!(t.cooked());
}

/// What a terminal sends for an arrow key and the like is skipped, and only that: keys read
/// together with it count.
#[test]
fn keys_next_to_an_escape_sequence_count() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    project(tmp.path(), &[("good", "r2", "echo > f")]);
    let mut t = Terminal::start(tmp.path(), &["watch"]);
    t.until("q: finish, then exit");
    // Up, F5 (longer), Home (as some terminals send it), Alt-f.
    t.press("y\x1b[A\x1b[15~\x1bOH\x1bfz");
    t.until("--- key 'y': nothing");
    t.until("--- key 'z': nothing");
    assert_eq!(t.seen.matches("--- key").count(), 2, "{}", t.seen);
    assert!(!t.seen.contains("nothing failed"), "{}", t.seen);
}

/// What xin writes to take the last of 40 rows for its status line, to draw on it, and to give
/// it back.
const RESERVE: &str = "\x1b[1;39r";
const DRAW: &str = "\x1b[40;1H\x1b[2K";
const RELEASE: &str = "\x1b7\x1b[r\x1b8\x1b[J";

/// Ctrl-Z gives the terminal back, the status line's row too, and `fg` takes it again.
#[test]
fn a_stopped_xin_leaves_the_terminal_alone() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    project(tmp.path(), &[("good", "r2", "echo > f")]);
    let mut t = Terminal::start(tmp.path(), &["watch"]);
    t.until(RESERVE);
    t.until("watching for changes");
    t.until(DRAW);
    for _ in 0..2 {
        t.press("\x1a");
        let stat = format!("/proc/{}/stat", t.child.id());
        let end = Instant::now() + Duration::from_secs(20);
        while !fs::read_to_string(&stat).unwrap().contains(") T ") {
            assert!(Instant::now() < end, "it doesn't stop:\n{}", t.seen);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(t.cooked());
        t.until(RELEASE);
        while let Ok(b) = t.output.recv_timeout(Duration::from_millis(200)) {
            t.seen.push_str(&String::from_utf8_lossy(&b));
        }
        assert!(!t.seen[t.at..].contains(DRAW), "{:?}", &t.seen[t.at..]);

        // SAFETY: a signal to our own child.
        unsafe { libc::kill(t.child.id() as libc::pid_t, libc::SIGCONT) };
        t.until(RESERVE);
        t.until(DRAW);
        assert!(!t.cooked());
    }
    t.press("q");
    t.exit_code();
    assert!(t.cooked());
}

/// The status line is on the last row, wherever that is, and gone at the end.
#[test]
fn the_status_line_follows_the_terminal() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    project(tmp.path(), &[("slow", "r2", "sleep 5; echo > f")]);
    let mut t = Terminal::start(tmp.path(), &["build"]);
    t.until(RESERVE);
    t.until(DRAW);
    t.until("▸1 ");
    t.until("cpu ");
    t.until(" mem ");
    // Narrow: the times and the usage don't fit together, and take turns.
    t.resize(30, 45);
    t.until("\x1b[1;29r");
    t.until("\x1b[30;1H\x1b[2K");
    let from = t.at;
    t.until(RELEASE);
    let lines: Vec<&str> = t.seen[from..]
        .split("\x1b[30;1H\x1b[2K")
        .map(|l| l.split("\x1b8").next().unwrap())
        .filter(|l| l.contains("▸1 "))
        .collect();
    let usage = lines.iter().filter(|l| l.contains(" mem ")).count();
    let times = lines.iter().filter(|l| l.contains(" · 0:0")).count();
    assert!(usage > 0 && times > 0, "{lines:?}");
    assert_eq!(usage + times, lines.len(), "{lines:?}");
    assert_eq!(t.exit_code(), Some(0));
    assert!(t.cooked());
    // One change of size, one more time taken.
    assert_eq!(t.seen.matches(";29r").count(), 1);
    assert_eq!(t.seen.matches(RESERVE).count(), 1);
}

/// No status line, and no keys, where there is no room, on a terminal that can't, and when it
/// is not wanted.
#[test]
fn no_status_line_without_room() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[("good", "r2", "sleep 0.5; echo > f")]);
    let build = &["build"][..];
    for (args, size, term, bar) in [
        (build, (4, 20), "xterm", true),
        (build, (3, 80), "xterm", false),
        (build, (24, 19), "xterm", false),
        (build, (24, 80), "dumb", false),
        (&["--no-status", "build"], (24, 80), "xterm", false),
    ] {
        let mut t = Terminal::of(dir, args, size, term);
        t.until("--- graph done:");
        assert_eq!(t.exit_code(), Some(0));
        while let Ok(b) = t.output.recv_timeout(Duration::from_millis(200)) {
            t.seen.push_str(&String::from_utf8_lossy(&b));
        }
        let reserved = format!("\x1b[1;{}r", size.0 - 1);
        let what = format!("{args:?} {size:?} {term}: {:?}", t.seen);
        assert_eq!(t.seen.contains(&reserved), bar, "{what}");
        // Colour is for every terminal that can.
        assert_eq!(t.seen.contains("\x1b[1m--- "), term != "dumb", "{what}");
        assert_eq!(t.seen.contains(RELEASE), bar, "{what}");
    }
}

/// Lines too long for the terminal are wrapped to it, their continuation in the column.
#[test]
fn lines_are_wrapped_to_the_terminal() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let words = "word ".repeat(30);
    project(dir, &[("bad", "r2", &format!("echo {words} >&2; exit 3"))]);
    let mut t = Terminal::of(dir, &["--no-status", "build"], (24, 60), "dumb");
    t.until("--- graph done");
    assert_eq!(t.exit_code(), Some(1));
    let block: Vec<&str> = t.seen.lines().filter(|l| l.contains("word word")).collect();
    assert!(block.len() > 1, "{:?}", t.seen);
    for l in &block {
        let l = l.trim_end();
        assert!(l.chars().count() <= 60, "{l:?}");
        assert!(l.starts_with("          "), "{l:?}");
    }
    // As wide as fits.
    assert!(
        block.iter().any(|l| l.trim_end().chars().count() > 50),
        "{block:?}"
    );
}

/// A graph for externs (D-208): `fig` is made from the file `data`, `page` from it and the
/// directory `text`, `book` from `page`. `watch`: that of `page` and of `note`, if any.
fn with_watchers(dir: &std::path::Path, page: Option<&str>, note: Option<&str>) {
    project(dir, &[]);
    if !dir.join("text").exists() {
        fs::create_dir(dir.join("text")).unwrap();
        fs::write(dir.join("text/main"), "one").unwrap();
        fs::write(dir.join("data"), "1").unwrap();
    }
    let meta = |w: Option<&str>| {
        let w = w.map(|w| format!(r#""watch":"{w}""#));
        w.unwrap_or_default()
    };
    let graph = format!(
        r#"{{"xin":1,"nodes":{{
        "base":{{"kind":"ingest","drv":{{"path":"base"}}}},
        "text":{{"kind":"ingest","drv":{{"path":"text"}}}},
        "data":{{"kind":"ingest","drv":{{"path":"data","name":"d"}}}},
        "fig":{{"kind":"build","drv":{{"base":"base","inputs":{{"d":"data"}},
            "script":"read x < $in_d/d || true; [ $x != bad ]; echo fig $x > f"}}}},
        "page":{{"kind":"build","drv":{{"base":"base","inputs":{{"doc":"text","fig":"fig:out/f"}},
            "script":"cat $in_doc/main $in_fig > f"}},"meta":{{{}}}}},
        "note":{{"kind":"build","drv":{{"base":"base","inputs":{{"doc":"text"}},
            "script":"cat $in_doc/main > f"}},"meta":{{{}}}}},
        "book":{{"kind":"build","drv":{{"base":"base","inputs":{{"page":"page"}},
            "script":"cat $in_page/f > f"}}}}
    }}}}"#,
        meta(page),
        meta(note)
    );
    fs::write(dir.join("xin.json"), graph).unwrap();
}

/// Rewrites its output every 20 ms, until the text says so.
const WATCHER: &str = "printf '\\\\033[2Jup\\\\n'; \
    while [ ! -e $in_doc/stop ]; do \
    cat $in_doc/main $in_fig > live 2> /dev/null || true; sleep 0.02; done; \
    echo last words; exit 5";

fn wait_for(path: &std::path::Path, text: &str) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let now = fs::read_to_string(path).unwrap_or_default();
        if now == text {
            return;
        }
        assert!(
            Instant::now() < end,
            "{}: {now:?}, not {text:?}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// D-208, from `e` to `q`: the job's own watcher runs in its place and sees the text as it is
/// saved, and the figure as its job makes it; the job is held, and built once the watcher ends.
#[test]
fn a_watcher_runs_in_place_of_its_job() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    with_watchers(dir, Some(WATCHER), None);
    let result = |name: &str| fs::read_to_string(dir.join(name).join("book/f")).unwrap_or_default();
    let mut t = Terminal::start(dir, &["watch"]);
    t.until("--- graph done");
    t.until("watching for changes");
    assert_eq!(result("results"), "onefig 1\n");

    t.press("e");
    t.until("--- e: starting the extern page once its inputs are there");
    t.until("the extern of page starts: new version");
    t.until_all(&[
        "page: its extern runs instead",
        "book: an extern runs in place of page",
        "2 held",
        "extern page runs: its outputs are in ",
        "page │",
        " up",
    ]);
    assert!(
        !t.seen.contains("\x1b[2Jup"),
        "its control sequences stay away"
    );
    let live = dir.join(".xin/watch/page/out/live");
    wait_for(&live, "onefig 1\n");
    t.until("extern: page");

    // The text goes straight to it, the figure once it is made. The results stay.
    fs::write(dir.join("text/main"), "two").unwrap();
    wait_for(&live, "twofig 1\n");
    fs::write(dir.join("data"), "2").unwrap();
    wait_for(&live, "twofig 2\n");
    // Saved as many editors do.
    fs::write(dir.join("text/.new"), "three").unwrap();
    fs::rename(dir.join("text/.new"), dir.join("text/main")).unwrap();
    wait_for(&live, "threefig 2\n");
    fs::write(dir.join("data"), "bad").unwrap();
    t.until("extern page: its input fig: failed; it keeps the last good one");
    fs::write(dir.join("text/main"), "four").unwrap();
    wait_for(&live, "fourfig 2\n");
    fs::write(dir.join("data"), "3").unwrap();
    wait_for(&live, "fourfig 3\n");
    assert_eq!(result("results"), "onefig 1\n");
    assert!(dir.join("results-partial").is_dir());

    t.press("e");
    t.until("--- e: ending the extern page, then building the job");
    t.until("the extern of page ended: new version");
    t.until("--- graph done");
    t.until("watching for changes");
    assert_eq!(result("results"), "fourfig 3\n");
    assert!(!dir.join("results-partial").exists());
    assert!(!t.seen.contains("last words"));

    // Again; this time it ends by itself.
    t.press("e");
    t.until("extern page runs");
    wait_for(&live, "fourfig 3\n");
    fs::write(dir.join("text/stop"), "").unwrap();
    t.until("last words");
    t.until("extern page ended by itself (exit code 5): building the job");
    fs::remove_file(dir.join("text/stop")).unwrap();
    fs::write(dir.join("text/main"), "five").unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while result("results") != "fivefig 3\n" {
        assert!(Instant::now() < end, "{}", t.seen);
        std::thread::sleep(Duration::from_millis(20));
    }

    // `q` builds what it held.
    t.press("e");
    t.until("extern page runs");
    fs::write(dir.join("text/main"), "six").unwrap();
    wait_for(&live, "sixfig 3\n");
    t.press("q");
    t.until("--- q: ending the extern of page, building what it held, then exiting");
    assert_eq!(t.exit_code(), Some(0), "{}", t.seen);
    assert_eq!(result("results"), "sixfig 3\n");
    assert!(t.cooked());

    // What happened is in the snapshots.
    let o = Command::new(XIN)
        .args(["snapshot", "list"])
        .current_dir(dir)
        .output()
        .unwrap();
    let list = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(list.contains("HELD"), "{list}");
}

/// One recipe under two ids (D-201), an extern in place of one: the other is a job as any other,
/// and what becomes of it is said.
#[test]
fn an_extern_doesnt_hold_a_job_with_the_same_recipe() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let script = "read x < $in_r || true; [ $x != bad ]; echo $x > f";
    project(dir, &[("a", "r1", script), ("z", "r1", script)]);
    let file = dir.join("xin.json");
    let graph = fs::read_to_string(&file).unwrap();
    let watched = graph.replacen(
        &format!(r#""script": "{script}"}}"#),
        &format!(r#""script": "{script}"}}, "meta": {{"watch": "sleep 1000"}}"#),
        1,
    );
    assert_ne!(graph, watched);
    fs::write(&file, watched).unwrap();
    let mut t = Terminal::start(dir, &["watch"]);
    t.until("  (2 ids)");
    t.until("watching for changes");
    t.press("e");
    t.until("a: its extern runs instead");
    t.until("extern a runs");
    fs::write(dir.join("r1"), "bad").unwrap();
    t.until("the sources of r1 changed");
    t.until_all(&["a: its extern runs instead", "FAILED"]);
    t.until_all(&["1 failed", "1 held"]);
    // One line for both only while both are built.
    assert_eq!(t.seen.matches(" ids)").count(), 1, "{}", t.seen);
    fs::write(dir.join("r1"), "two").unwrap();
    wait_for(&dir.join("results-partial/z/f"), "two\n");
    t.press("q");
    assert_eq!(t.exit_code(), Some(0), "{}", t.seen);
    assert_eq!(
        fs::read_to_string(dir.join("results/a/f")).unwrap(),
        "two\n"
    );
}

/// With several jobs that have a watcher the next key says which; more than one runs at once. A
/// version without it ends one, and so does Ctrl-C, which says what isn't built.
#[test]
fn e_chooses_among_watchers() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    with_watchers(dir, None, None);
    let mut t = Terminal::start(dir, &["watch"]);
    t.until("watching for changes");
    t.until("--- graph done");
    t.press("e");
    t.until("--- e: no job of this version declares a watcher");

    let note = "echo up; while :; do cat $in_doc/main > live; sleep 0.02; done";
    with_watchers(dir, Some(WATCHER), Some(note));
    t.until("--- graph done");
    t.press("e");
    t.until("--- e: start or end which job's watcher?");
    t.until("1  note");
    t.until("2  page");
    t.press("\x1b");
    t.until("--- e: none");
    t.press("e1");
    t.until("--- e: starting the extern note");
    t.until("extern note runs");
    t.press("e2");
    t.until("1  note  (runs)");
    t.until("--- e: starting the extern page");
    t.until("extern page runs");
    t.until("extern: 2 jobs");
    let live = |id: &str| dir.join(format!(".xin/watch/{id}/out/live"));
    wait_for(&live("page"), "onefig 1\n");
    wait_for(&live("note"), "one");

    // Another script: started again, in the same place. Without one, it ends.
    let other = "echo up; while :; do echo other > live; sleep 0.02; done";
    with_watchers(dir, Some(WATCHER), Some(other));
    t.until("extern note started again");
    wait_for(&live("note"), "other\n");
    with_watchers(dir, None, Some(other));
    t.until("extern page: its job has no watch= any more: ending it");
    t.until("--- graph done");
    assert!(dir.join("results/book/f").exists());

    t.press("\x03");
    t.until("not built: note (its own watcher ran instead)");
    assert_eq!(t.exit_code(), Some(130), "{}", t.seen);
}

/// A job that `xinfile.py` reads can't be left to a watcher: the program would wait for it.
#[test]
fn what_the_program_reads_is_no_extern() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(dir, &[]);
    fs::remove_file(dir.join("xin.json")).unwrap();
    fs::write(
        dir.join("xinfile.py"),
        r#"import xin

sh = xin.with_base(xin.ingest("base"))
r1 = xin.ingest("r1")
x = sh.build("x", script=t"cat {r1} > f", watch=t"cat {r1}")


async def main() -> None:
    await xin.read(x)
    sh.build("y", script=t"cat {x}/f > f", export=True)
"#,
    )
    .unwrap();
    let mut t = Terminal::start(dir, &["watch"]);
    t.until("--- graph done");
    t.press("e");
    t.until("--- e: x can't be an extern: the graph program reads it");
}
