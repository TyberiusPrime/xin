//! `xin watch` through the `xin` binary: what wakes it.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available. Fetches are offline (`file://`), but need `curl`.

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use common::{XIN, text, xin};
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
        for r in [
            Box::new(child.stdout.take().unwrap()) as Box<dyn std::io::Read + Send>,
            Box::new(child.stderr.take().unwrap()),
        ] {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for l in BufReader::new(r).lines().map_while(Result::ok) {
                    let _ = tx.send(l);
                }
            });
        }
        Watching {
            child,
            lines,
            seen: Vec::new(),
        }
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
                Err(_) => panic!(
                    "no line with {what:?} in {secs}s:\n{}",
                    self.seen.join("\n")
                ),
            }
        }
    }

    /// Wait until the file at `path` holds `text`; panics with all output after `secs`.
    fn until_result(&mut self, path: &std::path::Path, text: &str, secs: u64) {
        let end = std::time::Instant::now() + Duration::from_secs(secs);
        while fs::read_to_string(path).ok().as_deref() != Some(text) {
            if std::time::Instant::now() > end {
                panic!(
                    "{} is {:?}, not {text:?}, after {secs}s:\n{}",
                    path.display(),
                    fs::read_to_string(path).ok(),
                    self.seen.join("\n")
                );
            }
            self.quiet(200);
        }
    }

    /// The lines that arrive within `ms` (nothing expected).
    fn quiet(&mut self, ms: u64) -> Vec<String> {
        let end = std::time::Instant::now() + Duration::from_millis(ms);
        let mut got = Vec::new();
        while let Ok(l) = self
            .lines
            .recv_timeout(end.saturating_duration_since(std::time::Instant::now()))
        {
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
    assert_eq!(
        fs::read_to_string(dir.join("results/dl")).unwrap(),
        "second\n"
    );
    let repinned = fs::read_to_string(dir.join("xin.lock")).unwrap();
    assert!(
        repinned.contains("\"dl\"") && repinned != pinned,
        "{repinned}"
    );
}

/// D-108: also when it comes while the program runs, for another change: the graph is the same,
/// the pin isn't.
#[test]
fn a_lock_update_while_the_program_runs_is_not_lost() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let up = dir.join("upstream.txt");
    fs::write(&up, "first\n").unwrap();
    // No clock in there: it counts.
    let program = |n: u64| {
        format!(
            "import xin\nfor _ in range({n}):\n    pass\nxin.fetch(\"dl\", url=\"file://{}\")\n",
            up.display()
        )
    };
    fs::write(dir.join("xinfile.py"), program(0)).unwrap();
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);
    let old = fs::read_to_string(dir.join("xin.lock")).unwrap();
    assert!(old.contains("\"dl\""), "{old}");

    fs::write(dir.join("xinfile.py"), program(200_000_000)).unwrap();
    w.until("running xinfile.py", 10);
    // Under way.
    w.quiet(500);
    fs::write(&up, "second\n").unwrap();
    // Its only pin: as `xin lock update dl`, but at once.
    fs::remove_file(dir.join("xin.lock")).unwrap();
    w.until("new version", 20);
    w.until_result(&dir.join("results/dl/upstream.txt"), "second\n", 30);
}

/// A busybox base environment in `dir/base`.
fn base(dir: &std::path::Path) {
    let bin = dir.join("base/bin");
    fs::create_dir_all(&bin).unwrap();
    fs::copy(
        std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"),
        bin.join("busybox"),
    )
    .unwrap();
    for a in ["sh", "echo", "sleep", "cat"] {
        fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
    }
}

/// D-109: an edit of the program saved while the program runs (here: while a job it reads builds) is
/// a change of its own; the program runs again for it.
#[test]
fn an_edit_while_the_program_runs_is_not_lost() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    base(dir);
    // The first version is quick: only v1's read needs to take a while.
    let program = |mark: &str, extra: &str| {
        let wait = if mark == "v0" { "" } else { "sleep 1; " };
        format!(
            r#"import xin
sh = xin.with_base(xin.ingest("base"))
slow = sh.build("slow", script=t"{wait}echo {mark} > out.txt")

async def main():
    await xin.read_text(slow, "out.txt")
{extra}
"#
        )
    };
    fs::write(dir.join("xinfile.py"), program("v0", "")).unwrap();
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);

    // A change, and while its read builds, another.
    fs::write(dir.join("xinfile.py"), program("v1", "")).unwrap();
    w.until("running xinfile.py", 10);
    w.until("--- IFD: building slow", 10);
    fs::write(
        dir.join("xinfile.py"),
        program("v1", r#"xin.literal("extra", "E")"#),
    )
    .unwrap();
    // The second edit is seen: the program runs again (D-110: at once), and `extra` is built.
    w.until("written   extra", 60);
}

/// D-110: an edit stops a run of the program whose read takes long: its build is stopped
/// as by Ctrl-C (said without the Ctrl-C hint), and the program runs again at once.
#[test]
fn an_edit_stops_a_slow_build_for_reads() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    base(dir);
    let program = |script: &str, extra: &str| {
        format!(
            r#"import xin
sh = xin.with_base(xin.ingest("base"))
slow = sh.build("slow", script=t"{script}")

async def main():
    await xin.read_text(slow, "out.txt")
{extra}
"#
        )
    };
    fs::write(dir.join("xinfile.py"), program("echo v0 > out.txt", "")).unwrap();
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);
    let t = std::time::Instant::now();
    fs::write(
        dir.join("xinfile.py"),
        program("sleep 120; echo v1 > out.txt", ""),
    )
    .unwrap();
    w.until("--- IFD: building slow", 10);
    std::thread::sleep(Duration::from_millis(500));
    fs::write(
        dir.join("xinfile.py"),
        program("echo v2 > out.txt", r#"xin.literal("extra", "E")"#),
    )
    .unwrap();
    let line = w.until("stopping xinfile.py", 10);
    assert!(
        line.contains("xinfile.py changed: stopping xinfile.py, running it again"),
        "{line}"
    );
    w.until("written   extra", 30);
    w.until("graph done", 30);
    assert!(
        t.elapsed() < Duration::from_secs(60),
        "the build for reads wasn't stopped: {:?}",
        t.elapsed()
    );
    assert!(
        !w.seen.iter().any(|l| l.contains("Ctrl-C again")),
        "{}",
        w.seen.join("\n")
    );
    assert_eq!(
        fs::read_to_string(dir.join("results/slow/out.txt")).unwrap(),
        "v2\n"
    );
}

/// D-110: a program that doesn't end is stopped by the next edit.
#[test]
fn an_edit_stops_a_program_that_runs_on() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nxin.literal(\"a\", \"A\")\n",
    )
    .unwrap();
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nwhile True:\n    pass\n",
    )
    .unwrap();
    w.until("running xinfile.py", 10);
    std::thread::sleep(Duration::from_millis(500));
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nxin.literal(\"a\", \"A\")\nxin.literal(\"b\", \"B\")\n",
    )
    .unwrap();
    w.until("stopping xinfile.py", 10);
    w.until("written   b", 30);
}

/// D-117: an ingested file the program reads (`xin.read_text`) is part of what it was made
/// from, as it was before the program read it: an edit saved while the program runs (here:
/// while a slow job it reads builds, after it read the file) is a change, and the program runs
/// again. Both on the first run of `xin watch` and on a later run that reads a new source.
#[test]
fn an_edit_of_a_read_source_while_the_program_runs_is_not_lost() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    base(dir);
    // `slow` names the source, so each version builds it anew for the read and takes a while.
    let program = |name: &str| {
        format!(
            r#"import xin
sh = xin.with_base(xin.ingest("base"))
slow = sh.build("slow", script=t"sleep 1; echo {name} > out.txt")

async def main():
    text = await xin.read_text(xin.ingest("{name}"))
    await xin.read_text(slow, "out.txt")
    xin.literal("seen", text, filename="seen", export=True)
"#
        )
    };
    fs::write(dir.join("a.txt"), "a0").unwrap();
    fs::write(dir.join("b.txt"), "b0").unwrap();
    fs::write(dir.join("xinfile.py"), program("a.txt")).unwrap();

    // The first run.
    let mut w = Watching::start(dir);
    w.until("--- IFD: building slow", 30);
    fs::write(dir.join("a.txt"), "a1").unwrap();
    w.until_result(&dir.join("results/seen/seen"), "a1", 60);

    // A run that reads a source the last version didn't have.
    fs::write(dir.join("xinfile.py"), program("b.txt")).unwrap();
    w.until("running xinfile.py", 10);
    w.until("--- IFD: building slow", 10);
    fs::write(dir.join("b.txt"), "b1").unwrap();
    w.until_result(&dir.join("results/seen/seen"), "b1", 60);
}

/// D-206: a source the program didn't depend on makes a new version without running it. What it
/// read, what a job it read needs, and a file that becomes a directory do run it.
#[test]
fn only_sources_the_program_read_run_it_again() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    base(dir);
    for f in ["doc", "read", "needed", "kind"] {
        fs::write(dir.join(f), "0").unwrap();
    }
    let program = r#"import xin
sh = xin.with_base(xin.ingest("base"))
made = sh.build("made", script=t"cat {xin.ingest("needed")} > out.txt")

async def main():
    a = await xin.read_text(xin.ingest("read"))
    b = await xin.read_text(made, "out.txt")
    xin.literal("seen", a + b, filename="seen", export=True)
    sh.build("paper", script=t"cat {xin.ingest("doc")} > paper.txt", export=True)
    sh.build("other", script=t"echo {xin.ingest("kind")} > other.txt", export=True)
"#;
    fs::write(dir.join("xinfile.py"), program).unwrap();
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);
    let ran = |w: &Watching, from: usize| w.seen[from..].iter().any(|l| l.contains("running"));

    // Neither read: a version, and no run.
    let from = w.seen.len();
    fs::write(dir.join("doc"), "1").unwrap();
    let line = w.until("new version", 10);
    assert!(line.contains("the sources of doc changed"), "{line}");
    w.until("watching for changes", 60);
    w.until_result(&dir.join("results/paper/paper.txt"), "1", 10);
    assert!(!ran(&w, from), "{}", w.seen[from..].join("\n"));

    // Read by the program.
    fs::write(dir.join("read"), "1").unwrap();
    w.until("running xinfile.py", 10);
    w.until("watching for changes", 60);
    w.until_result(&dir.join("results/seen/seen"), "10", 10);

    // Needed by a job it read. With it, a source that isn't.
    fs::write(dir.join("doc"), "2").unwrap();
    fs::write(dir.join("needed"), "1").unwrap();
    let line = w.until("running xinfile.py", 10);
    assert!(line.contains("needed changed"), "{line}");
    w.until("watching for changes", 60);
    w.until_result(&dir.join("results/seen/seen"), "11", 10);
    w.until_result(&dir.join("results/paper/paper.txt"), "2", 10);

    // The program is told whether a source is a file.
    fs::remove_file(dir.join("kind")).unwrap();
    fs::create_dir(dir.join("kind")).unwrap();
    w.until("kind changed: running xinfile.py", 10);
    w.until("watching for changes", 60);

    // After a failed run, any source runs it again.
    fs::write(
        dir.join("xinfile.py"),
        format!("{program}    raise ValueError\n"),
    )
    .unwrap();
    w.until("xinfile.py failed", 30);
    // That look is still to take the sources as they are.
    w.quiet(500);
    fs::write(dir.join("doc"), "3").unwrap();
    w.until("running xinfile.py", 10);
    w.until("xinfile.py failed", 30);
}

/// D-207: a changed pin runs the program only if a job it read uses it, also one that several
/// jobs share. The others' jobs are evaluated anew from the same graph.
#[test]
fn only_pins_the_program_read_through_run_it_again() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (tool, sheet) = (dir.join("tool.txt"), dir.join("sheet.txt"));
    fs::write(&tool, "t0").unwrap();
    fs::write(&sheet, "s0").unwrap();
    // `copy` and `sheet` share a pin; the program reads `sheet`.
    fs::write(
        dir.join("xinfile.py"),
        format!(
            r#"import xin

async def main():
    xin.fetch("tool", url="file://{}", export=True)
    xin.fetch("copy", url="file://{sheet}", export=True)
    sheet = xin.fetch("sheet", url="file://{sheet}")
    text = await xin.read_text(sheet, "sheet.txt")
    xin.literal("seen", text, filename="seen", export=True)
"#,
            tool.display(),
            sheet = sheet.display()
        ),
    )
    .unwrap();
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);

    // The watcher is still to see the pins this version made.
    w.quiet(1500);
    let from = w.seen.len();
    fs::write(&tool, "t1").unwrap();
    assert!(xin(dir, &["lock", "update", "tool"]).status.success());
    let line = w.until("new version", 10);
    assert!(line.contains("xin.lock changed for tool"), "{line}");
    w.until("watching for changes", 60);
    w.until_result(&dir.join("results/tool/tool.txt"), "t1", 10);
    let lines = &w.seen[from..];
    assert!(
        !lines.iter().any(|l| l.contains("running")),
        "{}",
        lines.join("\n")
    );

    fs::write(&sheet, "s1").unwrap();
    assert!(xin(dir, &["lock", "update", "copy"]).status.success());
    let line = w.until("running xinfile.py", 10);
    assert!(line.contains("xin.lock changed for sheet"), "{line}");
    w.until("watching for changes", 60);
    w.until_result(&dir.join("results/seen/seen"), "s1", 10);
}

/// D-206 and D-207 for a nested project (D-205): what its program read, and through which pin,
/// runs the programs again; its other sources and pins don't.
#[test]
fn only_what_a_nested_program_read_runs_it_again() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let run = dir.join("run");
    fs::create_dir(&run).unwrap();
    for f in ["doc", "read", "kind"] {
        fs::write(run.join(f), "0").unwrap();
    }
    let (tool, sheet) = (dir.join("tool.txt"), dir.join("sheet.txt"));
    fs::write(&tool, "t0").unwrap();
    fs::write(&sheet, "s0").unwrap();
    fs::write(
        run.join("xinfile.py"),
        format!(
            r#"import xin

async def main():
    xin.fetch("tool", url="file://{}", export=True)
    sheet = xin.fetch("sheet", url="file://{}")
    text = await xin.read_text(sheet, "sheet.txt") + await xin.read_text(xin.ingest("read"))
    xin.literal("seen", text, filename="seen", export=True)
    xin.ingest("doc", "doc", export=True)
    xin.ingest("kind", "kind", export=True)
"#,
            tool.display(),
            sheet.display()
        ),
    )
    .unwrap();
    // Twice: its program runs once for both.
    fs::write(
        dir.join("xinfile.py"),
        "import xin\nfor n in ('one', 'two'):\n    xin.nest(n, 'run', export=True)\n",
    )
    .unwrap();
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);
    // The watcher is still to see the pins this version made.
    w.quiet(1500);
    let seen = |n: &str| dir.join(format!("results/{n}/seen/seen"));

    let from = w.seen.len();
    fs::write(run.join("doc"), "1").unwrap();
    let line = w.until("new version", 10);
    assert!(line.contains("doc changed"), "{line}");
    w.until("watching for changes", 60);
    fs::write(&tool, "t1").unwrap();
    assert!(xin(&run, &["lock", "update", "tool"]).status.success());
    let line = w.until("new version", 10);
    assert!(line.contains("xin.lock changed for"), "{line}");
    w.until("watching for changes", 60);
    w.until_result(&dir.join("results/two/tool/tool.txt"), "t1", 10);
    let lines = &w.seen[from..];
    assert!(
        !lines.iter().any(|l| l.contains("running")),
        "{}",
        lines.join("\n")
    );

    fs::write(run.join("read"), "1").unwrap();
    w.until("running xinfile.py", 10);
    w.until("watching for changes", 60);
    w.until_result(&seen("one"), "s01", 10);

    fs::write(&sheet, "s1").unwrap();
    assert!(xin(&run, &["lock", "update", "sheet"]).status.success());
    let line = w.until("running xinfile.py", 10);
    assert!(
        line.contains("xin.lock changed for one/sheet, two/sheet"),
        "{line}"
    );
    w.until("watching for changes", 60);
    w.until_result(&seen("two"), "s11", 10);

    fs::remove_file(run.join("kind")).unwrap();
    fs::create_dir(run.join("kind")).unwrap();
    w.until("run/kind changed: running xinfile.py", 10);
    w.until("watching for changes", 60);
}

/// D-151 under `xin watch`: each version removes an ephemeral download once what uses it is
/// done, and the next version that needs it downloads it again rather than carrying over a
/// path that is gone.
#[test]
fn ephemeral_outputs_go_after_each_version() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    base(dir);
    fs::write(dir.join("big.txt"), "data\n").unwrap();
    let url = format!("file://{}", dir.join("big.txt").display());
    let graph = |script: &str| {
        fs::write(
            dir.join("xin.json"),
            format!(
                r#"{{"xin": 1, "nodes": {{
"base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
"dl": {{"kind": "fetch", "drv": {{"url": "{url}"}}, "meta": {{"ephemeral": true}}}},
"top": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "dl"}}, "script": "{script}"}}}}}}}}"#
            ),
        )
        .unwrap();
    };
    graph("cat $in_r > f");
    let mut w = Watching::start(dir);
    let line = w.until("removed the outputs of ephemeral", 60);
    assert!(line.contains(" dl ("), "{line}");
    w.until("watching for changes", 10);
    assert_eq!(
        fs::read_to_string(dir.join("results/top/f")).unwrap(),
        "data\n"
    );

    graph("cat $in_r $in_r > f");
    w.until("new version", 10);
    let line = w.until("fetched   dl ", 60);
    assert!(line.contains("(downloaded"), "{line}");
    w.until("removed the outputs of ephemeral", 60);
    w.until("watching for changes", 10);
    assert_eq!(
        fs::read_to_string(dir.join("results/top/f")).unwrap(),
        "data\ndata\n"
    );
}

/// D-42, D-43: when `xin watch` ends, what the project wants kept in a shared store is what its
/// graph says now, not what it said when the watch started: a result placed there meanwhile
/// (the project has its own copy, so no link protects it) survives a GC there.
#[test]
fn the_end_of_a_watch_keeps_what_was_placed_meanwhile() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = &tmp.path().join("p");
    fs::create_dir(dir).unwrap();
    let lab = tmp.path().join("lab");
    let lab = lab.to_str().unwrap();
    let ok = |dir: &std::path::Path, args: &[&str]| {
        let o = xin(dir, args);
        assert!(o.status.success(), "xin {args:?}:\n{}", text(&o));
        text(&o)
    };
    ok(tmp.path(), &["store", "init", "--shared", lab]);
    base(dir);
    let graph = |meta: &str| {
        fs::write(
            dir.join("xin.json"),
            format!(
                r#"{{"xin": 1, "stores": [{{"name": "lab", "path": "{lab}"}}], "nodes": {{
"base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
"top": {{"kind": "build", "drv": {{"base": "base", "script": "echo hi > f"}}{meta}}}}}}}"#
            ),
        )
        .unwrap();
    };
    graph("");
    let mut w = Watching::start(dir);
    w.until("graph done: ✔", 60);
    w.until("watching for changes", 10);
    graph(r#", "meta": {"store": "lab"}"#);
    w.until("new version", 10);
    w.until("graph done: ✔", 60);
    w.until("watching for changes", 10);
    let out = ok(dir, &["store", "locations", "makeitso"]);
    assert!(out.contains("placed    top"), "{out}");

    let pid = w.child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-INT", &pid])
            .status()
            .unwrap()
            .success()
    );
    w.child.wait().unwrap();
    let out = ok(tmp.path(), &["--store", lab, "store", "gc"]);
    assert!(out.contains(" 0 deleted"), "{out}");
    ok(dir, &["store", "locations", "verify"]);
    Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(tmp.path())
        .status()
        .unwrap();
}

/// D-53: what is open stays so for a whole evaluation. For a graph that declares other stores or
/// remotes the watch starts again by itself: first the running jobs that graph keeps finish,
/// those it doesn't are cancelled, and nothing new starts.
#[test]
fn other_stores_or_remotes_start_the_watch_again() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = &tmp.path().join("p");
    fs::create_dir(dir).unwrap();
    let lab = tmp.path().join("lab");
    let lab = lab.to_str().unwrap();
    let init = || {
        let o = xin(tmp.path(), &["store", "init", "--shared", lab]);
        assert!(o.status.success(), "{}", text(&o));
    };
    base(dir);
    let job = |id: &str, script: &str, meta: &str| {
        format!(
            r#", "{id}": {{"kind": "build", "drv": {{"base": "base", "script": "{script}"}}, "meta": {{{meta}}}}}"#
        )
    };
    let graph = |declared: &str, jobs: &[String]| {
        fs::write(
            dir.join("xin.json"),
            format!(
                r#"{{"xin": 1, {declared} "nodes": {{"base": {{"kind": "ingest", "drv": {{"path": "base"}}}}{}}}}}"#,
                jobs.concat()
            ),
        )
        .unwrap();
    };
    let stores = format!(r#""stores": [{{"name": "lab", "path": "{lab}"}}],"#);
    let in_lab = r#""store": "lab""#;
    let top = job("top", "echo 1 > f", "");
    graph("", std::slice::from_ref(&top));
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);

    // A store that isn't there (yet): waits for a graph that can be built.
    graph(&stores, std::slice::from_ref(&top));
    let line = w.until("starting again", 10);
    assert!(
        line.ends_with("xin.json changed: other stores: starting again"),
        "{line}"
    );
    w.until("nothing runs: watching for changes", 30);
    init();
    // Nothing ran: a job goes to the new store at once.
    graph(&stores, &[top.clone(), job("a", "echo a > f", in_lab)]);
    w.until("trying again", 10);
    w.until("graph done: ✔", 60);
    w.until("watching for changes", 10);
    assert_eq!(fs::read_to_string(dir.join("results/a/f")).unwrap(), "a\n");
    let real = fs::canonicalize(dir.join("results/a/f")).unwrap();
    assert!(real.starts_with(fs::canonicalize(lab).unwrap()), "{real:?}");
    // And the watch goes on from there.
    graph(&stores, &[job("top", "echo 2 > f", "")]);
    w.until("new version, snapshot", 10);
    w.until("watching for changes", 60);

    // While jobs run: the one that stays the same finishes, and isn't run again; the other is
    // cancelled; the new one waits for its store.
    let keep = job("keep", "sleep 4; echo k > f", "");
    graph(&stores, &[keep.clone(), job("drop", "sleep 100", "")]);
    w.until("new version, snapshot", 10);
    w.quiet(1500);
    w.seen.clear();
    let next = job("next", "echo n > f", "");
    graph("", &[keep.clone(), next]);
    let line = w.until("starting again", 10);
    assert!(
        line.ends_with("other stores: starting again once the running jobs it keeps are done"),
        "{line}"
    );
    w.until("built     keep", 30);
    assert!(!w.seen.iter().any(|l| l.contains("  next")), "{:?}", w.seen);
    w.until("built     next", 30);
    w.until("graph done: ✔", 10);
    w.until("watching for changes", 10);
    let seen = w.seen.join("\n");
    assert_eq!(seen.matches("built     keep").count(), 1, "{seen}");
    assert!(seen.contains("cached    keep"), "{seen}");
    assert_eq!(
        fs::read_to_string(dir.join("results/keep/f")).unwrap(),
        "k\n"
    );

    // Taken back before the running job is done: nothing starts again, the version goes on.
    let slow = job("slow", "sleep 5; echo s > f", "");
    graph("", std::slice::from_ref(&slow));
    w.until("new version, snapshot", 10);
    w.quiet(1000);
    w.seen.clear();
    graph(&stores, std::slice::from_ref(&slow));
    w.until("starting again once", 10);
    graph("", &[slow.clone(), job("more", "echo m > f", "")]);
    w.until("new version, snapshot", 10);
    w.until("built     more", 10);
    w.until("built     slow", 30);
    w.until("watching for changes", 10);
    let seen = w.seen.join("\n");
    assert_eq!(seen.matches("starting again").count(), 1, "{seen}");

    // Remotes too.
    graph(
        r#""remotes": [{"name": "hub", "url": "http://127.0.0.1:9", "keys": ["hub:WGZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmY="]}],"#,
        &[slow],
    );
    let line = w.until("starting again", 10);
    assert!(line.contains("other remotes"), "{line}");
    w.until("watching for changes", 60);
    Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(tmp.path())
        .status()
        .unwrap();
}

/// The same with a graph program, whose reads are built for it, here in the store it newly
/// declares: the edit runs it once, and starting again once more; a job that runs meanwhile
/// finishes, and a store that isn't there is waited out.
#[test]
fn a_program_with_another_store_starts_the_watch_again() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = &tmp.path().join("p");
    fs::create_dir(dir).unwrap();
    let lab = tmp.path().join("lab");
    let lab = lab.to_str().unwrap();
    let o = xin(tmp.path(), &["store", "init", "--shared", lab]);
    assert!(o.status.success(), "{}", text(&o));
    base(dir);
    let program = |store: &str, option: &str, read: &str| {
        fs::write(
            dir.join("xinfile.py"),
            format!(
                r#"import xin
{store}
sh = xin.with_base(xin.ingest("base"))
names = sh.build("names", script=t"echo {read} > f"{option})
sh.build("keep", script=t"sleep 5; echo k > f")

async def main():
    for n in (await xin.read_text(names, "f")).split():
        sh.build("j/" + n, script=t"echo got {{n}} > f")
    print("program ran")
"#
            ),
        )
        .unwrap();
    };
    program("", "", "a");
    let mut w = Watching::start(dir);
    w.until("built     j/a", 60);
    w.quiet(500);
    w.seen.clear();
    // While `keep` runs.
    let declared = format!(r#"lab = xin.project.store("lab", "{lab}")"#);
    program(&declared, ", store=lab", "b c");
    w.until("xinfile.py changed: running xinfile.py", 10);
    let line = w.until("starting again", 20);
    assert_eq!(
        line,
        "--- other stores: starting again once the running jobs it keeps are done"
    );
    w.until("built     keep", 30);
    let seen = w.seen.join("\n");
    assert!(!seen.contains("  j/b"), "{seen}");
    w.until("graph done: ✔", 30);
    w.until("watching for changes", 10);
    let seen = w.seen.join("\n");
    assert_eq!(seen.matches("program ran").count(), 2, "{seen}");
    assert_eq!(seen.matches("starting again").count(), 1, "{seen}");
    assert_eq!(seen.matches("built     keep").count(), 1, "{seen}");
    for (f, want) in [("j/b", "got b\n"), ("j/c", "got c\n"), ("keep", "k\n")] {
        let f = dir.join("results").join(f).join("f");
        assert_eq!(fs::read_to_string(f).unwrap(), want);
    }
    assert!(!dir.join("results/j/a").exists());
    let names = fs::canonicalize(dir.join("results/names/f")).unwrap();
    assert!(
        names.starts_with(fs::canonicalize(lab).unwrap()),
        "{names:?}"
    );

    // An edit is an ordinary version again.
    w.seen.clear();
    program(&declared, ", store=lab", "b d");
    w.until("new version, snapshot", 20);
    w.until("built     j/d", 30);
    w.until("watching for changes", 10);
    let seen = w.seen.join("\n");
    assert_eq!(seen.matches("program ran").count(), 1, "{seen}");
    assert!(!seen.contains("starting again"), "{seen}");

    // A store that isn't there: the build for reads says so, and the next edit is taken.
    let gone = declared.replace(lab, &format!("{lab}-gone"));
    program(&gone, "", "b d");
    w.until("xinfile.py failed: nothing runs until the next change", 30);
    let seen = w.seen.join("\n");
    assert!(seen.contains("lab-gone"), "{seen}");
    program("", "", "e");
    w.until("other stores: starting again", 20);
    w.until("built     j/e", 30);
    w.until("watching for changes", 10);
    Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(tmp.path())
        .status()
        .unwrap();
}

/// What wakes a watch of a graph file: a source's content, also in a directory made since, a
/// source that comes back; not xin's own writes, nor a file that is no source.
#[test]
fn edited_sources_are_a_new_version() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    base(dir);
    fs::create_dir_all(dir.join("tree/a")).unwrap();
    fs::write(dir.join("tree/a/f"), "1").unwrap();
    fs::write(dir.join("one"), "1").unwrap();
    fs::write(
        dir.join("xin.json"),
        r#"{"xin": 1, "nodes": {
"base": {"kind": "ingest", "drv": {"path": "base"}},
"one": {"kind": "ingest", "drv": {"path": "one"}},
"tree": {"kind": "ingest", "drv": {"path": "tree"}},
"j": {"kind": "build", "drv": {"base": "base", "inputs": {"o": "one", "t": "tree"},
  "script": "for f in $in_o $in_t/*/* $in_t/*/*/*; do [ -f $f ] && cat $f; done > f; true"}}}}"#,
    )
    .unwrap();
    let result = dir.join("results/j/f");
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);
    assert_eq!(fs::read_to_string(&result).unwrap(), "11");

    let mut edit = |what: &str, says: &str, gives: &str, f: &dyn Fn()| {
        // Its own writes wake it too, and that look would find this change.
        w.quiet(1000);
        f();
        let line = w.until("new version", 10);
        assert!(line.contains(says), "{what}: {line}");
        // Each run stands apart.
        let before = w.seen.iter().rev().nth(1).unwrap();
        assert_eq!(before, "", "{what}: {:?}", w.seen);
        w.until("watching for changes", 60);
        assert_eq!(fs::read_to_string(&result).unwrap(), gives, "{what}");
    };
    let one = "the sources of one changed: new version, snapshot ";
    let tree = "the sources of tree changed: new version, snapshot ";
    edit("a file", one, "21", &|| {
        fs::write(dir.join("one"), "2").unwrap()
    });
    edit("a file in a tree", tree, "22", &|| {
        fs::write(dir.join("tree/a/f"), "2").unwrap()
    });
    edit("a new directory", tree, "223", &|| {
        fs::create_dir(dir.join("tree/a/new")).unwrap();
        fs::write(dir.join("tree/a/new/g"), "3").unwrap();
    });
    edit("in the new directory", tree, "224", &|| {
        fs::write(dir.join("tree/a/new/g"), "4").unwrap()
    });
    edit(
        "both",
        "the sources of one, tree changed: new version",
        "332",
        &|| {
            fs::write(dir.join("one"), "3").unwrap();
            fs::write(dir.join("tree/a/f"), "3").unwrap();
            fs::write(dir.join("tree/a/new/g"), "2").unwrap();
        },
    );

    // Gone, then back.
    fs::remove_file(dir.join("one")).unwrap();
    w.until("new version", 10);
    w.until("does not exist", 10);
    w.until("watching for changes", 60);
    fs::write(dir.join("one"), "5").unwrap();
    w.until(one, 10);
    w.until("watching for changes", 60);
    assert_eq!(fs::read_to_string(&result).unwrap(), "532");

    // No source: nothing.
    fs::write(dir.join("other"), "x").unwrap();
    let woke = w.quiet(1500);
    assert!(!woke.iter().any(|l| l.contains("new version")), "{woke:?}");
}

/// A graph file or lock that doesn't load: `xin watch` starts with it, or goes on after it,
/// says so once, and takes the next one that loads.
#[test]
fn a_broken_graph_is_waited_out() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    base(dir);
    let json = dir.join("xin.json");
    let graph = |script: &str| {
        fs::write(
            &json,
            format!(
                r#"{{"xin": 1, "nodes": {{"base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
"j": {{"kind": "build", "drv": {{"base": "base", "script": "{script}"}}}}}}}}"#
            ),
        )
        .unwrap();
    };
    let result = dir.join("results/j/f");
    fs::write(&json, "{").unwrap();
    let mut w = Watching::start(dir);
    w.until("nothing runs: watching for changes", 60);
    // The error is on stderr: it may come after.
    if !w.seen.iter().any(|l| l.contains("xin.json: ")) {
        w.until("xin.json: ", 10);
    }
    // Still broken: tried again, and said again.
    fs::write(&json, "{}").unwrap();
    w.until("xin.json changed: trying again", 10);
    w.until("nothing runs: watching for changes", 10);
    // Another file changes nothing.
    fs::write(dir.join("other"), "x").unwrap();
    let woke = w.quiet(1000);
    assert!(woke.iter().all(String::is_empty), "{woke:?}");
    graph("echo 1 > f");
    w.until("xin.json changed: trying again", 10);
    w.until("graph done: ✔", 60);
    w.until("watching for changes", 10);
    assert_eq!(fs::read_to_string(&result).unwrap(), "1\n");

    // Broken later: said once, though its directory changes again.
    fs::write(&json, "{").unwrap();
    let line = w.until("xin.json: ", 10);
    assert!(
        line.ends_with("(nothing runs until the next change)"),
        "{line}"
    );
    fs::write(dir.join("other"), "y").unwrap();
    let woke = w.quiet(1000);
    assert!(woke.iter().all(String::is_empty), "{woke:?}");
    // The same graph as before the mistake: nothing to do.
    graph("echo 1 > f");
    let woke = w.quiet(1000);
    assert!(woke.iter().all(String::is_empty), "{woke:?}");
    // The same for the lock.
    let lock = fs::read_to_string(dir.join("xin.lock")).ok();
    fs::write(dir.join("xin.lock"), "{").unwrap();
    let line = w.until("xin.lock", 10);
    assert!(
        line.ends_with("(nothing runs until the next change)"),
        "{line}"
    );
    fs::write(dir.join("other"), "z").unwrap();
    let woke = w.quiet(1000);
    assert!(woke.iter().all(String::is_empty), "{woke:?}");
    match lock {
        Some(l) => fs::write(dir.join("xin.lock"), l).unwrap(),
        None => fs::remove_file(dir.join("xin.lock")).unwrap(),
    }
    graph("echo 2 > f");
    w.until("new version", 10);
    w.until("watching for changes", 60);
    assert_eq!(fs::read_to_string(&result).unwrap(), "2\n");

    // Broken while a job runs: that goes on.
    graph("echo 3 > f; sleep 3");
    w.until("new version", 10);
    w.quiet(500);
    fs::write(&json, "{").unwrap();
    let line = w.until("xin.json: ", 10);
    assert!(
        line.ends_with("(the previous version's jobs keep running)"),
        "{line}"
    );
    w.until("graph done: ✔", 30);
    assert_eq!(fs::read_to_string(&result).unwrap(), "3\n");
}

/// An edit while jobs run: those that are as before run on in the new version, the others are
/// cancelled, and the old version says how many of each.
#[test]
fn a_superseded_version_says_what_it_carried_over() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    base(dir);
    let write = |mark: &str| {
        let job = |id: &str, inputs: &str, script: &str| {
            format!(
                r#""{id}": {{"kind": "build", "drv": {{"base": "base", "inputs": {{{inputs}}}, "script": "{script}"}}}}"#
            )
        };
        let nodes = [
            r#""base": {"kind": "ingest", "drv": {"path": "base"}}"#.to_owned(),
            job("keep", "", "sleep 4; echo > f"),
            job("change", "", &format!("echo {mark} > f; sleep {mark}")),
            job("use", r#""c": "change""#, "cat $in_c/f > f"),
        ];
        let text = format!(r#"{{"xin": 1, "nodes": {{{}}}}}"#, nodes.join(", "));
        fs::write(dir.join("new"), text).unwrap();
        fs::rename(dir.join("new"), dir.join("xin.json")).unwrap();
    };
    write("60");
    let mut w = Watching::start(dir);
    w.until("ingested  base", 60);
    std::thread::sleep(std::time::Duration::from_secs(1));
    write("0");
    let line = w.until(" superseded (", 10);
    assert!(
        line.starts_with("--- snapshot ")
            && line.ends_with(" superseded (2 unfinished job(s) carried over; cancelled: change)"),
        "{line}"
    );
    w.until("--- graph done: ✔ 4 nodes", 30);
    assert_eq!(fs::read(dir.join("results/use/f")).unwrap(), b"0\n");
}

/// Sources and the graph file behind symlinks: pointing a link elsewhere is a change of the
/// source, wherever on the way to it the link is, and so is an edit of what it points to.
#[test]
fn links_on_the_way_to_a_file_are_watched() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let link = |to: &str, at: &std::path::Path| {
        // Replaced in one step, as `ln -sfn` does.
        let tmp = at.with_extension("new");
        fs_err::os::unix::fs::symlink(to, &tmp).unwrap();
        fs::rename(&tmp, at).unwrap();
    };
    let tmp = tempfile::tempdir().unwrap();
    let dir = &tmp.path().join("p");
    fs::create_dir(dir).unwrap();
    base(dir);
    for (d, t) in [("v1", "1"), ("v2", "2")] {
        fs::create_dir_all(tmp.path().join("else").join(d)).unwrap();
        fs::write(tmp.path().join("else").join(d).join("f"), t).unwrap();
    }
    // data/file -> links/current/f, links/current -> else/v1
    fs::create_dir(dir.join("data")).unwrap();
    fs::create_dir(tmp.path().join("links")).unwrap();
    let current = tmp.path().join("links/current");
    let file = dir.join("data/file");
    link("../else/v1", &current);
    link("../../links/current/f", &file);
    let graph = |script: &str| {
        fs::write(
            tmp.path().join("else/graph.json"),
            format!(
                r#"{{"xin": 1, "nodes": {{"base": {{"kind": "ingest", "drv": {{"path": "base"}}}},
"src": {{"kind": "ingest", "drv": {{"path": "data/file"}}}},
"j": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"s": "src"}}, "script": "{script}"}}}}}}}}"#
            ),
        )
        .unwrap();
    };
    graph("cat $in_s > f");
    link("../else/graph.json", &dir.join("xin.json"));
    let result = dir.join("results/j/f");
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);
    assert_eq!(fs::read_to_string(&result).unwrap(), "1");

    let src = "the sources of src changed: new version";
    for (what, says, gives, f) in [
        (
            "a link on the way",
            src,
            "2",
            &(|| link("../else/v2", &current)) as &dyn Fn(),
        ),
        ("the file it leads to now", src, "3", &|| {
            fs::write(tmp.path().join("else/v2/f"), "3").unwrap()
        }),
        ("the link itself", src, "1", &|| {
            link("../../else/v1/f", &file)
        }),
        (
            "the graph file's target",
            "xin.json changed: new version",
            "11",
            &|| graph("cat $in_s $in_s > f"),
        ),
    ] {
        // Its own writes wake it too, and that look would find this change.
        w.quiet(1000);
        eprintln!("changing {what}");
        f();
        let line = w.until("new version", 10);
        assert!(line.contains(says), "{what}: {line}");
        w.until("watching for changes", 60);
        assert_eq!(fs::read_to_string(&result).unwrap(), gives, "{what}");
    }
}

/// D-205: what a nested project's program and lock say is watched as ours is.
#[test]
fn a_nested_project_is_watched() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let sub = dir.join("sub");
    fs::create_dir(&sub).unwrap();
    let up = dir.join("upstream.txt");
    fs::write(&up, "first\n").unwrap();
    fs::write(sub.join("data.txt"), "a\n").unwrap();
    fs::write(
        dir.join("xinfile.py"),
        "import xin\n\nxin.nest('s', 'sub', export=True)\n",
    )
    .unwrap();
    let program = |more: &str| {
        let url = up.display();
        let text = format!(
            "import xin\n\nxin.ingest('data.txt', export=True)\nxin.fetch('dl', url='file://{url}', export=True)\n{more}"
        );
        fs::write(sub.join("xinfile.py"), text).unwrap();
    };
    program("");
    let at = |f: &str| dir.join("results/s").join(f);
    let mut w = Watching::start(dir);
    w.until("watching for changes", 60);
    let woke = w.quiet(1500);
    assert!(!woke.iter().any(|l| l.contains("new version")), "{woke:?}");
    w.until_result(&at("dl/upstream.txt"), "first\n", 10);

    fs::write(sub.join("data.txt"), "b\n").unwrap();
    w.until_result(&at("data.txt/data.txt"), "b\n", 30);
    program("xin.literal('note', 'n', export=True)\n");
    w.until_result(&at("note/note"), "n", 30);
    w.quiet(500);

    fs::write(&up, "second\n").unwrap();
    let o = xin(dir, &["lock", "update", "s/dl"]);
    assert!(o.status.success(), "{}", common::text(&o));
    let line = w.until("changed for", 10);
    assert!(line.contains("s/dl"), "{line}");
    w.until_result(&at("dl/upstream.txt"), "second\n", 30);
    let lock = fs::read_to_string(sub.join("xin.lock")).unwrap();
    let ours = fs::read_to_string(dir.join("xin.lock")).unwrap();
    assert!(
        lock.contains("\"dl\"") && !ours.contains("dl"),
        "{lock}{ours}"
    );
}

/// Two impure jobs, `second` with the output of `first` as input: nothing here runs a sandbox.
fn impure_jobs(dir: &std::path::Path) {
    fs::create_dir_all(dir.join("base")).unwrap();
    fs::write(dir.join("base/b"), "b").unwrap();
    fs::create_dir_all(dir.join("made")).unwrap();
    fs::write(dir.join("made/hits.tsv"), "hit").unwrap();
    fs::write(
        dir.join("xin.json"),
        r#"{"xin": 1, "nodes": {
"base": {"kind": "ingest", "drv": {"path": "base"}},
"first": {"kind": "impure", "drv": {"base": "base", "script": "search"}},
"second": {"kind": "impure", "drv": {"base": "base", "inputs": {"h": "first"}, "script": "again"}}
}}"#,
    )
    .unwrap();
}

/// D-197: an impure job waits (exit code 3, also of a dry run); the pin `xin lock adopt` makes is
/// a change for `xin watch`, though it is new. Once, and only for what waits for it.
#[test]
fn an_adopted_result_wakes_a_watch() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    impure_jobs(dir);
    let mut w = Watching::start(dir);
    w.until("waiting   first", 60);
    w.until("held      second: waits for first", 10);
    w.until("(1 waiting, 1 held)", 10);
    w.until("watching for changes", 10);
    let woke = w.quiet(1000);
    assert!(!woke.iter().any(|l| l.contains("new version")), "{woke:?}");
    assert_eq!(xin(dir, &["build", "-n"]).status.code(), Some(3));

    let adopt = |job: &str| {
        let o = xin(dir, &["lock", "adopt", job, "made"]);
        assert!(o.status.success(), "{}", text(&o));
        text(&o)
    };
    let out = adopt("first");
    assert!(
        out.contains("it is the result of ih_") && !out.contains("oh=\""),
        "{out}"
    );
    let line = w.until("new version", 10);
    assert!(line.contains("xin.lock changed for first"), "{line}");
    w.until("cached    first", 10);
    w.until("waiting   second", 10);
    w.until("watching for changes", 10);
    adopt("second");
    let line = w.until("new version", 10);
    assert!(line.contains("xin.lock changed for second"), "{line}");
    w.until("cached    second", 10);
    w.until("watching for changes", 10);
    let woke = w.quiet(1000);
    assert!(!woke.iter().any(|l| l.contains("new version")), "{woke:?}");

    // Forgotten and adopted again: the same pin is a change again.
    assert!(xin(dir, &["lock", "update", "second"]).status.success());
    w.until("waiting   second", 10);
    w.until("watching for changes", 10);
    adopt("second");
    w.until("cached    second", 10);
    drop(w);

    // Everything has its result; with another input, they wait again; undone, they don't.
    assert_eq!(xin(dir, &["build"]).status.code(), Some(0));
    fs::write(dir.join("base/b"), "other").unwrap();
    let o = xin(dir, &["build"]);
    assert_eq!(o.status.code(), Some(3), "{}", text(&o));
    fs::write(dir.join("base/b"), "b").unwrap();
    assert_eq!(xin(dir, &["build"]).status.code(), Some(0));

    // A check never runs them, and says so.
    let o = xin(dir, &["check"]);
    assert!(
        text(&o).contains("unverified: first second"),
        "{}",
        text(&o)
    );
}

/// Adopt `made` for the job named in the last line that says how.
fn adopt_as_told(dir: &std::path::Path, seen: &[String]) {
    let told = seen.iter().rev().find_map(|l| {
        let (_, rest) = l.split_once("xin lock adopt ")?;
        rest.split_once(" <dir>").map(|(job, _)| job.to_owned())
    });
    let told = told.expect("how to adopt");
    assert!(told.starts_with("ih_"), "{told}");
    let o = xin(dir, &["lock", "adopt", &told, "made"]);
    assert!(o.status.success(), "{}", text(&o));
}

/// D-197: a program that reads what an impure job is to give fails until it has its result, which
/// runs it again: also if `xin watch` started that way, and with another job later.
#[test]
fn an_adopted_result_runs_a_program_that_reads_it() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    impure_jobs(dir);
    fs::remove_file(dir.join("xin.json")).unwrap();
    let program = |script: &str| {
        let text = format!(
            r#"import xin

sh = xin.with_base(xin.ingest("base"))

async def main():
    hits = sh.impure("hits", script="{script}")
    text = await xin.read_text(hits, "hits.tsv")
    xin.literal("seen", text + "{script}", filename="seen", export=True)
"#
        );
        fs::write(dir.join("xinfile.py"), text).unwrap();
    };
    program("one");
    let mut w = Watching::start(dir);
    w.until("nothing runs: watching for changes", 60);
    // No graph or snapshot has the job.
    adopt_as_told(dir, &w.seen);
    w.until("xin.lock changed: trying again", 10);
    w.until("watching for changes", 60);
    w.until_result(&dir.join("results/seen/seen"), "hitone", 10);

    program("two");
    w.until("xinfile.py failed", 60);
    w.quiet(500);
    adopt_as_told(dir, &w.seen);
    let line = w.until("running xinfile.py", 10);
    assert!(line.contains("xin.lock changed for hits"), "{line}");
    w.until_result(&dir.join("results/seen/seen"), "hittwo", 20);
}

/// D-197: the same for a netbuild that failed without a pin.
#[test]
fn a_result_adopted_for_a_failed_netbuild_wakes_a_watch() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    base(dir);
    fs::create_dir_all(dir.join("made")).unwrap();
    fs::write(dir.join("made/a"), "right").unwrap();
    fs::write(
        dir.join("xin.json"),
        r#"{"xin": 1, "nodes": {
"base": {"kind": "ingest", "drv": {"path": "base"}},
"net": {"kind": "netbuild", "drv": {"base": "base", "script": "exit 1"}}
}, "exports": {"default": {"net": ["out"]}}}"#,
    )
    .unwrap();
    let mut w = Watching::start(dir);
    w.until("FAILED    net", 20);
    w.until("watching for changes", 20);
    let o = xin(dir, &["lock", "adopt", "net", "made"]);
    assert!(o.status.success(), "{}", text(&o));
    let line = w.until("new version", 10);
    assert!(line.contains("xin.lock changed for net"), "{line}");
    w.until("cached    net", 10);
    w.until_result(&dir.join("results/net/a"), "right", 10);
}
