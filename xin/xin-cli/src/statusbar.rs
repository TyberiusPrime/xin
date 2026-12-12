//! The status line of `xin build` and `xin watch` on a terminal (D-107): one row at the
//! bottom that says what is going on now (jobs running, queued, being looked up, waiting for
//! their inputs; what the watcher does; the CPUs and memory our scope uses), redrawn a few
//! times a second, while everything else scrolls above it.
//!
//! [`Status`] is what is known, shared by the evaluating thread, the watcher's thread and the
//! drawing thread; it exists without a terminal too (the watcher asks it whether jobs run).
//! [`Bar`] draws it, on a terminal only.

use std::io::{IsTerminal, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use xin_graph::Load;

use crate::style;

/// How often the line is redrawn while something runs (the spinner turns)…
const BUSY: Duration = Duration::from_millis(200);
/// …and while nothing does (the CPU and memory figures still change).
const IDLE: Duration = Duration::from_secs(1);
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

#[derive(Default)]
struct State {
    /// The evaluation, once one started.
    load: Option<Load>,
    /// What the watcher does, if not just waiting for a change (`xin watch`).
    phase: Option<String>,
    /// `xin watch`: the evaluator waits for changes when it is done.
    watching: bool,
    /// Why the latest change didn't make a new version (`xin watch`).
    broken: Option<String>,
    /// When the current version's evaluation started.
    since: Option<Instant>,
    /// When the current version was done: how long it took, and the local time then.
    finished: Option<(Duration, String)>,
    /// The current version's jobs that went wrong, with the first line of why (`f`).
    failed: std::collections::BTreeMap<String, String>,
    /// …and how many were skipped because an input went wrong.
    skipped: usize,
    /// Bumped on every change: the drawing thread redraws at once.
    changes: u64,
}

/// What is known about the build now; cheap to clone, shared between threads.
#[derive(Clone, Default)]
pub struct Status {
    inner: Arc<(Mutex<State>, Condvar)>,
}

impl Status {
    pub fn new(watching: bool) -> Self {
        let s = Status::default();
        s.update(|st| st.watching = watching);
        s
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        let (m, cv) = &*self.inner;
        let mut st = m.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut st);
        st.changes += 1;
        cv.notify_all();
    }

    fn read<T>(&self, f: impl FnOnce(&State) -> T) -> T {
        f(&self.inner.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// From [`xin_graph::Context::load`]. Unchanged counts are not news.
    pub fn load(&self, l: &Load) {
        if self.read(|st| st.load.as_ref() != Some(l)) {
            self.update(|st| st.load = Some(l.clone()));
        }
    }

    /// A version's evaluation starts.
    pub fn version_started(&self) {
        self.update(|st| {
            st.since = Some(Instant::now());
            st.finished = None;
            st.failed.clear();
            st.skipped = 0;
        });
    }

    /// The current version is done: how long it took (since [`Self::version_started`]), and
    /// the local time now.
    pub fn version_done(&self) -> (Duration, String) {
        let done = (
            self.read(|st| st.since.map(|s| s.elapsed()))
                .unwrap_or_default(),
            crate::watch::now(),
        );
        self.update(|st| st.finished = Some(done.clone()));
        done
    }

    /// Job `id` of the current version settled as `s`: remember it if it went wrong.
    pub fn settled(&self, id: &str, s: &xin_graph::Status) {
        use xin_graph::Status as S;
        let why = match s {
            S::Failed { why, .. } => why
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .unwrap_or("failed")
                .to_owned(),
            S::Blocked { .. } => {
                "conflicting realisations (builds of the same inputs gave different outputs)"
                    .to_owned()
            }
            S::Differs { .. } => "the network gave other content than its pin".to_owned(),
            S::Skipped { .. } => {
                self.update(|st| st.skipped += 1);
                return;
            }
            _ => return,
        };
        self.update(|st| {
            st.failed.insert(id.to_owned(), why);
        });
    }

    /// The current version's jobs that went wrong (`f`, D-107): a `---` line, then each with
    /// the first line of why and where its log is.
    pub fn failed_report(&self) -> Vec<String> {
        self.read(|st| {
            let skipped = match st.skipped {
                0 => String::new(),
                n => format!(" ({n} skipped: an input went wrong)"),
            };
            if st.failed.is_empty() {
                return vec![format!(
                    "--- {} nothing failed in this version so far{skipped}",
                    crate::watch::now()
                )];
            }
            let mut out = vec![format!(
                "--- {} failed: {} job(s){skipped}",
                crate::watch::now(),
                st.failed.len()
            )];
            for (id, why) in &st.failed {
                out.push(format!("    {id}: {why}"));
                out.push(format!(
                    "        logs: \"xin job log {}\"",
                    xin_graph::shell_word(id)
                ));
            }
            out
        })
    }

    /// What the watcher does now (`None`: it waits for a change).
    pub fn phase(&self, what: Option<String>) {
        if self.read(|st| st.phase != what) {
            self.update(|st| st.phase = what);
        }
    }

    /// The latest change didn't give a usable graph (`Some`: what to say), or it did.
    pub fn broken(&self, why: Option<String>) {
        if self.read(|st| st.broken != why) {
            self.update(|st| st.broken = why);
        }
    }

    /// Whether jobs of an earlier version are still running or about to.
    /// `xin watch`.
    pub fn watching(&self) -> bool {
        self.read(|st| st.watching)
    }

    pub fn busy(&self) -> bool {
        self.read(|st| st.load.as_ref().is_some_and(busy))
    }

    /// What runs now, for a person who asked (Enter, D-107): a `---` line with the counts,
    /// then each running job with how long it has run, longest first.
    pub fn running_report(&self) -> Vec<String> {
        self.read(|st| {
            let phase = st
                .phase
                .as_ref()
                .map(|p| format!(" ({p})"))
                .unwrap_or_default();
            let Some(l) = st.load.as_ref() else {
                return vec![format!(
                    "--- {} nothing is running yet{phase}",
                    crate::watch::now()
                )];
            };
            if !busy(l) {
                let then = if st.watching {
                    "; watching for changes"
                } else {
                    ""
                };
                return vec![format!(
                    "--- {} nothing is running: {}/{} done{then}{phase}",
                    crate::watch::now(),
                    l.done,
                    l.total
                )];
            }
            let mut also = vec![format!("{}/{} done", l.done, l.total)];
            if l.draining {
                also.push("starting nothing (x)".to_owned());
            }
            for (n, what) in [
                (l.queued, "waiting for CPUs/memory"),
                (l.deciding, "looking up"),
                (l.downloading, "downloading"),
                (l.blocked(), "waiting for inputs"),
                (l.failed, "failed"),
            ] {
                if n > 0 {
                    also.push(format!("{n} {what}"));
                }
            }
            let mut out = vec![format!(
                "--- {} running: {} job(s) ({}){phase}",
                crate::watch::now(),
                l.running,
                also.join(", ")
            )];
            out.extend(
                l.jobs
                    .iter()
                    .map(|(id, since)| format!("    {:>7}  {id}", clock(since.elapsed()))),
            );
            if l.stopping > 0 {
                out.push(format!(
                    "    and {} cancelled job(s) of an earlier version, stopping",
                    l.stopping
                ));
            }
            out
        })
    }

    /// The line, without colour, in parts: (text, colour). `spin` turns the spinner.
    fn parts(&self, spin: usize, usage: Option<&str>) -> Vec<(String, Option<&'static str>)> {
        self.read(|st| {
            let mut out: Vec<(String, Option<&'static str>)> = Vec::new();
            let running = st.load.as_ref().is_some_and(busy);
            let active = running || st.phase.is_some();
            out.push((
                if active {
                    SPINNER[spin % SPINNER.len()].to_string()
                } else {
                    "·".to_owned()
                },
                Some(style::CYAN),
            ));
            if let Some(p) = &st.phase {
                out.push((format!(" {p}"), Some(style::BOLD)));
            }
            match &st.load {
                Some(l) if running => {
                    if l.draining {
                        out.push((
                            " finishing, starting nothing (x) ·".to_owned(),
                            Some(style::YELLOW),
                        ));
                    }
                    let mut counts = vec![format!("{}/{} done", l.done, l.total)];
                    for (n, what) in [
                        (l.running, "running"),
                        (l.queued, "waiting for CPUs/memory"),
                        (l.deciding, "looking up"),
                        (l.downloading, "downloading"),
                        (l.blocked(), "waiting for inputs"),
                        (l.stopping, "cancelled, stopping"),
                    ] {
                        if n > 0 || what == "running" {
                            counts.push(format!("{n} {what}"));
                        }
                    }
                    let elapsed = st
                        .since
                        .map(|s| format!("  {}", clock(s.elapsed())))
                        .unwrap_or_default();
                    out.push((format!(" {}{elapsed}", counts.join(" · ")), None));
                    if l.failed > 0 {
                        out.push((format!(" · {} failed", l.failed), Some(style::RED)));
                    }
                }
                Some(l) => {
                    let failed = if l.failed > 0 {
                        format!(", {} failed", l.failed)
                    } else {
                        String::new()
                    };
                    if !l.draining {
                        let (mark, rest) = summary(
                            l.total,
                            l.failed,
                            l.skipped,
                            st.finished.as_ref().map(|(took, at)| (*took, at.as_str())),
                        );
                        out.push((format!(" {} done:", mark.0), mark.1));
                        out.extend(rest);
                    } else {
                        out.push((
                            format!(" stopped (x): {}/{} done{failed}", l.done, l.total),
                            None,
                        ));
                    }
                    if st.watching && st.phase.is_none() {
                        out.push((" · watching for changes".to_owned(), Some(style::DIM)));
                    }
                }
                None if st.phase.is_none() && st.watching => {
                    out.push((" watching for changes".to_owned(), Some(style::DIM)))
                }
                None => {}
            }
            if let Some(b) = &st.broken {
                out.push((format!(" · {b}"), Some(style::YELLOW)));
            }
            if let Some(u) = usage {
                out.push((format!("  │ {u}"), Some(style::DIM)));
            }
            out
        })
    }
}

/// Something is running, queued or still to do (but for `x`, D-122: running only).
fn busy(l: &Load) -> bool {
    if l.draining {
        return l.running + l.stopping > 0;
    }
    l.done < l.total || l.running + l.queued + l.deciding + l.downloading + l.stopping > 0
}

/// A version's end, in parts (text, colour): the mark (`✔`, or `✘` when a node went wrong),
/// then ` 42 nodes (1 failed, 1 skipped) in 3.2s at 14:03:12`; the time if known, the time
/// of day unless empty.
#[allow(clippy::type_complexity)]
pub fn summary(
    total: usize,
    failed: usize,
    skipped: usize,
    finished: Option<(Duration, &str)>,
) -> (
    (&'static str, Option<&'static str>),
    Vec<(String, Option<&'static str>)>,
) {
    let mark = if failed + skipped == 0 {
        ("✔", Some(style::BOLD_GREEN))
    } else {
        ("✘", Some(style::RED))
    };
    let mut rest = vec![(format!(" {}", plural(total, "node", "nodes")), None)];
    let bad: Vec<(String, Option<&'static str>)> = [
        (failed, "failed", style::RED),
        (skipped, "skipped", style::YELLOW),
    ]
    .into_iter()
    .filter(|(n, ..)| *n > 0)
    .map(|(n, what, sgr)| (format!("{n} {what}"), Some(sgr)))
    .collect();
    for (i, b) in bad.into_iter().enumerate() {
        rest.push((if i == 0 { " (" } else { ", " }.to_owned(), None));
        rest.push(b);
    }
    if failed + skipped > 0 {
        rest.push((")".to_owned(), None));
    }
    if let Some((took, at)) = finished {
        let at = if at.is_empty() {
            String::new()
        } else {
            format!(" at {at}")
        };
        rest.push((format!(" in {}{at}", duration(took)), None));
    }
    (mark, rest)
}

/// `1 node`, `2 nodes`.
pub fn plural(n: usize, one: &str, more: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { more })
}

/// How long something took: `0.4s`, `12.3s`, `4m05s`, `2h03m`.
pub fn duration(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{:.1}s", d.as_secs_f64()),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    }
}

/// `m:ss`, or `h:mm:ss`.
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// The status line on the terminal, while it lives. Dropping it removes the line.
pub struct Bar {
    stop: Arc<AtomicBool>,
    status: Status,
    thread: Option<JoinHandle<()>>,
}

impl Bar {
    /// Draw `status` on the bottom row, if stdout is a terminal (not `dumb`) and `enabled`.
    /// `scope`: the cgroup whose CPU and memory are shown; `cpus`: the CPUs builds may use.
    pub fn start(
        status: &Status,
        enabled: bool,
        scope: Option<PathBuf>,
        cpus: usize,
    ) -> Option<Bar> {
        let tty =
            std::io::stdout().is_terminal() && std::env::var_os("TERM").is_none_or(|t| t != "dumb");
        if !enabled || !tty {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (status, stop) = (status.clone(), stop.clone());
            std::thread::Builder::new()
                .name("xin-status".into())
                .spawn(move || draw_loop(&status, &stop, scope, cpus))
                .ok()?
        };
        Some(Bar {
            stop,
            status: status.clone(),
            thread: Some(thread),
        })
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wake it up.
        self.status.update(|_| {});
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn draw_loop(status: &Status, stop: &AtomicBool, scope: Option<PathBuf>, cpus: usize) {
    let out = std::io::stdout();
    let mut rows_set: Option<u16> = None;
    let mut spin = 0usize;
    let mut cpu_before: Option<(u64, Instant)> = None;
    let mut cpu_rate: Option<f64> = None;
    let mut seen = u64::MAX;
    while !stop.load(Ordering::Relaxed) {
        let Some((rows, cols)) = term_size() else {
            std::thread::sleep(IDLE);
            continue;
        };
        // CPU over the last interval, memory now.
        let mut usage = None;
        if let Some((usec, mem)) = scope
            .as_deref()
            .and_then(xin_sandbox::cgroup::cpu_and_memory)
        {
            let now = Instant::now();
            if let Some((u0, t0)) = cpu_before {
                let wall = now.duration_since(t0).as_micros() as f64;
                if wall > 50_000.0 {
                    cpu_rate = Some(usec.saturating_sub(u0) as f64 / wall);
                    cpu_before = Some((usec, now));
                }
            } else {
                cpu_before = Some((usec, now));
            }
            let cpu = cpu_rate
                .map(|r| format!("cpu {r:.1}/{cpus} · "))
                .unwrap_or_default();
            usage = Some(format!("{cpu}mem {}", crate::util::human(mem)));
        }
        let text = fit(
            &status.parts(spin, usage.as_deref()),
            usize::from(cols).saturating_sub(1),
        );
        {
            let mut o = out.lock();
            if rows_set != Some(rows) {
                let _ = o.write_all(style::bar_reserve(rows).as_bytes());
                rows_set = Some(rows);
                ON_SCREEN.store(true, Ordering::SeqCst);
            }
            let _ = o.write_all(style::bar_draw(rows, &text).as_bytes());
            let _ = o.flush();
        }
        // Wait for a change, or the next turn of the spinner.
        let (m, cv) = &*status.inner;
        let st = m.lock().unwrap_or_else(|e| e.into_inner());
        let active = st.phase.is_some() || st.load.as_ref().is_some_and(busy);
        let wait = if active { BUSY } else { IDLE };
        let changes = st.changes;
        let st = if changes == seen {
            cv.wait_timeout(st, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0
        } else {
            st
        };
        seen = st.changes;
        drop(st);
        if active {
            spin += 1;
        }
        // At most a few redraws a second, however busy the build is.
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut o = out.lock();
    if ON_SCREEN.swap(false, Ordering::SeqCst) {
        let _ = o.write_all(style::BAR_RELEASE);
    }
    let _ = o.flush();
}

/// The parts cut to `width` characters (the colour added after cutting).
fn fit(parts: &[(String, Option<&'static str>)], width: usize) -> String {
    let mut left = width;
    let mut out = String::new();
    for (text, sgr) in parts {
        if left == 0 {
            break;
        }
        let cut: String = text.chars().take(left).collect();
        left -= cut.chars().count();
        out.push_str(&match sgr {
            Some(s) => style::paint(style::Stream::Out, s, &cut),
            None => cut,
        });
    }
    out
}

/// The terminal's rows and columns (stdout), if it has room for a status line.
fn term_size() -> Option<(u16, u16)> {
    // SAFETY: TIOCGWINSZ fills a winsize; the fd is stdout's.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::ioctl(std::io::stdout().as_raw_fd(), libc::TIOCGWINSZ, &mut ws) };
    (r == 0 && ws.ws_row >= 4 && ws.ws_col >= 20).then_some((ws.ws_row, ws.ws_col))
}

/// The status line holds the terminal's last row (read from signal handlers).
static ON_SCREEN: AtomicBool = AtomicBool::new(false);

/// Give the terminal its last row back, if the status line has it. Async-signal-safe.
pub fn release_terminal() {
    if ON_SCREEN.swap(false, Ordering::SeqCst) {
        // SAFETY: write(2) is async-signal-safe; the bytes are static.
        unsafe {
            libc::write(
                libc::STDOUT_FILENO,
                style::BAR_RELEASE.as_ptr().cast(),
                style::BAR_RELEASE.len(),
            )
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(s: &Status, usage: Option<&str>) -> String {
        s.parts(0, usage).into_iter().map(|(t, _)| t).collect()
    }

    #[test]
    fn says_what_runs() {
        let s = Status::new(true);
        assert_eq!(line(&s, None), "· watching for changes");
        s.phase(Some("running xinfile.py".into()));
        assert_eq!(line(&s, None), "⠋ running xinfile.py");
        s.phase(None);
        let now = Instant::now();
        let jobs = vec![
            ("a/slow".to_owned(), now - Duration::from_secs(62)),
            ("b".to_owned(), now),
        ];
        let l = Load {
            total: 10,
            done: 3,
            failed: 1,
            skipped: 1,
            running: 2,
            queued: 1,
            deciding: 0,
            downloading: 0,
            stopping: 1,
            draining: false,
            jobs,
        };
        s.load(&l);
        let report = s.running_report();
        assert!(report[0].ends_with(" running: 2 job(s) (3/10 done, 1 waiting for CPUs/memory, 4 waiting for inputs, 1 failed)"), "{report:?}");
        assert_eq!(
            report[1..],
            [
                "       1:02  a/slow",
                "       0:00  b",
                "    and 1 cancelled job(s) of an earlier version, stopping"
            ]
        );
        assert!(s.busy());
        assert_eq!(
            line(&s, Some("cpu 1.5/8 · mem 1.0G")),
            "⠋ 3/10 done · 2 running · 1 waiting for CPUs/memory · 4 waiting for inputs · 1 cancelled, stopping · 1 failed  │ cpu 1.5/8 · mem 1.0G"
        );
        s.load(&Load {
            done: 10,
            running: 0,
            queued: 0,
            stopping: 0,
            jobs: vec![],
            ..l.clone()
        });
        assert!(!s.busy());
        assert!(
            s.running_report()[0]
                .ends_with(" nothing is running: 10/10 done; watching for changes")
        );
        assert!(s.failed_report()[0].ends_with(" nothing failed in this version so far"));
        s.settled(
            "a b",
            &xin_graph::Status::Failed {
                why: "\n  exit code 1\nmore".into(),
                ih: None,
                record: None,
                kept: None,
            },
        );
        s.settled(
            "c",
            &xin_graph::Status::Skipped {
                because: "a b failed".into(),
            },
        );
        let r = s.failed_report();
        assert!(
            r[0].ends_with(" failed: 1 job(s) (1 skipped: an input went wrong)"),
            "{r:?}"
        );
        assert_eq!(
            r[1..],
            [
                "    a b: exit code 1",
                "        logs: \"xin job log 'a b'\""
            ]
        );
        s.version_started();
        assert!(s.failed_report()[0].ends_with(" nothing failed in this version so far"));
        assert_eq!(
            line(&s, None),
            "· ✘ done: 10 nodes (1 failed, 1 skipped) · watching for changes"
        );
        // `x` (D-122): what runs finishes, what waits counts as nothing to do.
        s.load(&Load {
            done: 4,
            running: 1,
            jobs: vec![("b".to_owned(), now)],
            draining: true,
            ..l.clone()
        });
        assert!(s.busy());
        assert_eq!(
            line(&s, None),
            "⠋ finishing, starting nothing (x) · 4/10 done · 1 running · 1 waiting for CPUs/memory · 4 waiting for inputs · 1 cancelled, stopping  0:00 · 1 failed"
        );
        s.load(&Load {
            done: 4,
            running: 0,
            queued: 0,
            stopping: 0,
            jobs: vec![],
            draining: true,
            ..l.clone()
        });
        assert!(!s.busy());
        assert_eq!(
            line(&s, None),
            "· stopped (x): 4/10 done, 1 failed · watching for changes"
        );
        s.load(&Load {
            done: 10,
            running: 0,
            queued: 0,
            stopping: 0,
            jobs: vec![],
            ..l.clone()
        });
        s.broken(Some("xinfile.py failed".into()));
        assert_eq!(
            line(&s, None),
            "· ✘ done: 10 nodes (1 failed, 1 skipped) · watching for changes · xinfile.py failed"
        );
        s.load(&Load {
            failed: 0,
            skipped: 0,
            total: 1,
            ..s.read(|st| st.load.clone()).unwrap()
        });
        s.broken(None);
        let (took, at) = s.version_done();
        assert_eq!(at.len(), 8, "{at}");
        assert_eq!(
            line(&s, None),
            format!(
                "· ✔ done: 1 node in {} at {at} · watching for changes",
                duration(took)
            )
        );
    }

    #[test]
    fn summaries() {
        let text = |((mark, _), rest): ((&str, _), Vec<(String, _)>)| {
            mark.to_owned() + &rest.into_iter().map(|(t, _)| t).collect::<String>()
        };
        let d = Duration::from_millis(3_250);
        assert_eq!(text(summary(42, 0, 0, Some((d, "")))), "✔ 42 nodes in 3.2s");
        assert_eq!(
            text(summary(42, 1, 0, Some((d, "14:03:12")))),
            "✘ 42 nodes (1 failed) in 3.2s at 14:03:12"
        );
        assert_eq!(
            text(summary(2, 1, 1, None)),
            "✘ 2 nodes (1 failed, 1 skipped)"
        );
        assert_eq!(text(summary(1, 0, 1, None)), "✘ 1 node (1 skipped)");
        assert_eq!(duration(Duration::from_secs(125)), "2m05s");
        assert_eq!(duration(Duration::from_secs(7_380)), "2h03m");
    }

    #[test]
    fn cut_to_width() {
        let parts = vec![
            ("⠋ abc".to_owned(), None),
            ("defgh".to_owned(), Some(style::DIM)),
        ];
        assert_eq!(fit(&parts, 7), "⠋ abcde");
        assert_eq!(fit(&parts, 100), "⠋ abcdefgh");
        assert_eq!(clock(Duration::from_secs(75)), "1:15");
        assert_eq!(clock(Duration::from_secs(3725)), "1:02:05");
    }
}
