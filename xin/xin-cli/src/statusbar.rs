//! The status line of `xin build`, `xin watch` and `xin check` on a terminal (D-107, D-135,
//! D-136): one row at the bottom that says what is going on now, in groups: messages (what the
//! watcher does, `x`), where the nodes ended up, what they are doing (running, on the network,
//! queued, waiting for inputs), the times, the CPUs and memory our scope uses. Redrawn on
//! every change and once a second, while everything else scrolls above it.
//!
//! [`Status`] is what is known, shared by the evaluating thread, the watcher's thread and the
//! drawing thread; it exists without a terminal too (the watcher asks it whether jobs run).
//! [`Bar`] draws it, on a terminal only.

use crate::format::{clock, duration, plural};
use std::io::{IsTerminal, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use xin_graph::Load;

use crate::style;

/// How often the line is redrawn: the clocks move once a second (see [`State::tick`]), the CPU
/// and memory figures change too.
const IDLE: Duration = Duration::from_secs(1);
/// Seconds the times and the usage each show when they take turns (D-136).
const TURN: u64 = 3;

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
    /// `q` (D-169): `xin watch` ends once the current version is done.
    exit: bool,
    /// The jobs an extern runs in place of (D-208).
    externs: Vec<String>,
    /// When the current version's evaluation started.
    since: Option<Instant>,
    /// When the current version was done: how long it took, and the local time then.
    finished: Option<(Duration, String)>,
    /// The current version's jobs that went wrong, with the first line of why (`f`).
    failed: std::collections::BTreeMap<String, String>,
    /// …and how many were skipped because an input went wrong.
    skipped: usize,
    /// See [`Status::unpinned`].
    unpinned: Vec<(xin_store::Lock, String)>,
    /// Bumped on every change: the drawing thread redraws at once.
    changes: u64,
}

impl State {
    /// The "now" the line's clocks count to: it moves in whole seconds from the start of the
    /// current version, so all clocks change together, not each when its own second is up
    /// (up to a second apart). A clock started after it shows 0:00.
    fn tick(&self) -> Instant {
        let now = Instant::now();
        match self.since {
            Some(s) => s + Duration::from_secs(now.saturating_duration_since(s).as_secs()),
            None => now,
        }
    }

    /// How long until [`Self::tick`] moves on.
    fn until_tick(&self) -> Duration {
        let now = Instant::now();
        (self.tick() + Duration::from_secs(1)).saturating_duration_since(now)
    }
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
            st.unpinned.clear();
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
        if let Some(key) = crate::build::unpinned_key(s) {
            self.update(|st| {
                st.unpinned.push((key, id.to_owned()));
            });
        }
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
        self.went_wrong(id, &why);
    }

    /// Job `id` went wrong in a way only the caller knows (`xin check`: it differs): `why`, for
    /// `f`.
    pub fn went_wrong(&self, id: &str, why: &str) {
        self.update(|st| {
            st.failed.insert(id.to_owned(), why.to_owned());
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

    /// `q` was pressed (D-169): `true`, xin watch ends once the current version is done.
    pub fn exit(&self, on: bool) {
        self.update(|st| st.exit = on);
    }

    /// The jobs an extern runs in place of, or will (D-208).
    pub fn externs(&self, jobs: Vec<String>) {
        self.update(|st| st.externs = jobs);
    }

    /// Whether the current version is over (done, or stopped by `x`), or there is none
    /// because the program doesn't load: `xin watch` waits for a change.
    pub fn between_versions(&self) -> bool {
        self.read(|st| match &st.load {
            Some(l) => !busy(l),
            None => st.broken.is_some(),
        })
    }

    /// The latest change didn't give a usable graph (`Some`: what to say), or it did.
    pub fn broken(&self, why: Option<String>) {
        if self.read(|st| st.broken != why) {
            self.update(|st| st.broken = why);
        }
    }

    /// The lock keys a first pin of which gives a job of this version the result it had none for
    /// (D-197), with the job: `xin watch` takes such a pin as a change.
    pub fn unpinned(&self) -> Vec<(xin_store::Lock, String)> {
        self.read(|st| st.unpinned.clone())
    }

    /// `xin watch`.
    pub fn watching(&self) -> bool {
        self.read(|st| st.watching)
    }

    /// Whether jobs of an earlier version are still running or about to.
    pub fn busy(&self) -> bool {
        self.read(|st| st.load.as_ref().is_some_and(busy))
    }

    /// What runs now, for a person who asked (Enter, D-107): a `---` line, then the status
    /// line's groups in words (D-136), then each running task with how long it has run and
    /// how long it is expected to (D-175), longest first.
    pub fn running_report(&self) -> Vec<String> {
        self.read(|st| {
            let phase = st
                .phase
                .as_ref()
                .map(|p| format!(" ({p})"))
                .unwrap_or_default();
            let now = crate::watch::now();
            let Some(l) = st.load.as_ref() else {
                return vec![format!("--- {now} nothing is running yet{phase}")];
            };
            if !busy(l) {
                let then = if st.watching {
                    "; watching for changes"
                } else {
                    ""
                };
                return vec![format!(
                    "--- {now} nothing is running: {}{then}{phase}",
                    ended_words(l)
                )];
            }
            let x = if l.draining {
                ", starting nothing new (x)"
            } else {
                ""
            };
            let mut network = Vec::new();
            for (n, what) in [
                (l.deciding, "looking up"),
                (l.downloading, "downloading"),
                (l.fetching, "fetching"),
                (l.netbuilding, "netbuilding"),
            ] {
                if n > 0 {
                    network.push(format!("{n} {what}"));
                }
            }
            let network = if network.is_empty() {
                String::new()
            } else {
                format!(" ({})", network.join(", "))
            };
            let mut out = vec![
                format!("--- {now} running{x}{phase}"),
                format!("    {}", ended_words(l)),
                format!(
                    "    ▸ {} running · ↓ {} network{network} · ⋯ {} waiting for CPU/memory · ∘ {} waiting for inputs",
                    l.running,
                    l.network(),
                    l.queued,
                    l.blocked()
                ),
            ];
            // What each is expected to take, from earlier runs (D-175): a column only if any
            // has an estimate.
            let expected: Vec<String> = l
                .jobs
                .iter()
                .map(|t| {
                    t.expected
                        .map(|e| format!(" of ~{}", clock(e)))
                        .unwrap_or_default()
                })
                .collect();
            let width = expected.iter().map(|e| e.chars().count()).max().unwrap_or(0);
            out.extend(l.jobs.iter().zip(&expected).map(|(t, e)| {
                format!(
                    "    {:>7}{e:<width$}  {} {}",
                    clock(t.started.elapsed()),
                    if t.network { '↓' } else { '▸' },
                    t.id
                )
            }));
            if l.stopping > 0 {
                out.push(format!(
                    "    and {} of an earlier version, stopping",
                    plural(l.stopping, "cancelled job", "cancelled jobs")
                ));
            }
            out
        })
    }

    /// The line in its groups (D-136); [`layout`] fits it to the terminal. `usage`: the CPU
    /// and memory figures, if known.
    fn line(&self, usage: Option<&str>) -> Line {
        self.read(|st| {
            let running = st.load.as_ref().is_some_and(busy);
            let mut line = Line::default();
            if let Some(p) = &st.phase {
                line.messages.push((p.clone(), Some(style::BOLD)));
            }
            match &st.load {
                Some(l) if running => {
                    if l.draining {
                        line.messages
                            .push(("x: finishing".to_owned(), Some(style::WARN)));
                    }
                }
                Some(l) if l.draining => line.messages.push(("stopped (x)".to_owned(), None)),
                Some(l) => line.messages.push(if l.failed + l.skipped == 0 {
                    ("✔ done".to_owned(), Some(style::BOLD_GREEN))
                } else {
                    ("✘ done".to_owned(), Some(style::FAILED))
                }),
                None if st.phase.is_none() && st.watching => line
                    .messages
                    .push(("watching for changes".to_owned(), Some(style::DIM))),
                None => {}
            }
            match st.externs.as_slice() {
                [] => {}
                [one] => line.messages.push((format!("extern: {one}"), None)),
                more => line
                    .messages
                    .push((format!("extern: {} jobs", more.len()), None)),
            }
            if let Some(b) = &st.broken {
                line.messages.push((b.clone(), Some(style::WARN)));
            }
            if st.exit {
                line.messages
                    .push(("q: then exit".to_owned(), Some(style::WARN)));
            }
            let Some(l) = &st.load else {
                return line;
            };
            // Where the nodes ended up.
            let mut ended = vec![
                (
                    format!("✔{}", l.done - l.failed - l.skipped - l.held),
                    Some(style::OK),
                ),
                (" ".to_owned(), None),
                (
                    format!("✘{}", l.failed),
                    Some(if l.failed > 0 {
                        style::FAILED
                    } else {
                        style::DIM
                    }),
                ),
            ];
            if l.skipped > 0 {
                ended.push((format!("+{}", l.skipped), Some(style::SKIPPED)));
            }
            if l.held > 0 {
                ended.push((format!(" ‖{}", l.held), Some(style::SKIPPED)));
            }
            ended.push((format!(" ∑{}", l.total), None));
            line.counts.push(ended);
            // What goes on now: always while running, else only what is left.
            let live = [l.running, l.network(), l.queued, l.blocked(), l.stopping];
            if running || live.iter().any(|n| *n > 0) {
                let mut g = vec![(
                    format!(
                        "▸{} ↓{} ⋯{} ∘{}",
                        l.running,
                        l.network(),
                        l.queued,
                        l.blocked()
                    ),
                    None,
                )];
                if l.stopping > 0 {
                    g.push((format!(" ↯{}", l.stopping), Some(style::DIM)));
                }
                line.counts.push(g);
            }
            // Times: so far and the running tasks' ages; or how long it took, and when.
            if running {
                if let Some(s) = st.since {
                    let now = st.tick();
                    let age = |t: Instant| clock(now.saturating_duration_since(t));
                    let mut t = age(s);
                    match (l.jobs.last(), l.jobs.first()) {
                        (Some(newest), Some(oldest)) if l.jobs.len() > 1 => {
                            t += &format!(" · {}–{}", age(newest.started), age(oldest.started));
                        }
                        (Some(only), _) => t += &format!(" · {}", age(only.started)),
                        _ => {}
                    }
                    line.times.push((t, None));
                }
                if let Some(u) = usage {
                    line.usage.push((u.to_owned(), Some(style::DIM)));
                }
            } else {
                if let Some((took, at)) = &st.finished {
                    let at = if at.is_empty() {
                        String::new()
                    } else {
                        format!(" at {at}")
                    };
                    line.times.push((format!("{}{at}", clock(*took)), None));
                }
                if st.watching && st.phase.is_none() {
                    line.usage.push(("watching".to_owned(), Some(style::DIM)));
                }
            }
            line
        })
    }

    /// The line as parts (text, colour), fitted to `width` columns as far as alternating and
    /// shortening go (D-136); `turn`: which of times and usage shows when only one fits.
    fn parts(&self, usage: Option<&str>, width: usize, turn: bool) -> Vec<Part> {
        layout(&self.line(usage), width, turn)
    }
}

/// A piece of the line: text, and its colour.
type Part = (String, Option<&'static str>);

/// The status line in its groups (D-136), not yet fitted to the terminal.
#[derive(Default)]
struct Line {
    /// The phase, `x: finishing`, the end, a broken change: shortened first.
    messages: Vec<Part>,
    /// Where the nodes ended up; what goes on now. Always shown.
    counts: Vec<Vec<Part>>,
    /// How long so far, the running tasks' ages; and the CPU and memory (or `watching`):
    /// they take turns when both don't fit.
    times: Vec<Part>,
    usage: Vec<Part>,
}

fn width(parts: &[Part]) -> usize {
    parts.iter().map(|(t, _)| t.chars().count()).sum()
}

/// `line` as parts within `width` if it can be: both of times and usage, else one of them
/// (`turn` says which), with the messages cut short if still needed. What is still too wide
/// [`fit`] cuts.
fn layout(line: &Line, width_: usize, turn: bool) -> Vec<Part> {
    let assemble = |messages: &[Part], tails: &[&Vec<Part>]| {
        let mut out: Vec<Part> = Vec::new();
        let mut groups: Vec<Vec<Part>> = Vec::new();
        if !messages.is_empty() {
            let mut g = Vec::new();
            for (i, m) in messages.iter().enumerate() {
                if i > 0 {
                    g.push((" · ".to_owned(), None));
                }
                g.push(m.clone());
            }
            groups.push(g);
        }
        groups.extend(line.counts.iter().cloned());
        groups.extend(tails.iter().filter(|t| !t.is_empty()).map(|t| (*t).clone()));
        for (i, g) in groups.into_iter().enumerate() {
            if i > 0 {
                out.push((" │ ".to_owned(), Some(style::DIM)));
            }
            out.extend(g);
        }
        out
    };
    let both = [&line.times, &line.usage];
    let all = assemble(&line.messages, &both);
    if width(&all) <= width_ {
        return all;
    }
    let tails: Vec<&Vec<Part>> = if line.times.is_empty() || line.usage.is_empty() {
        both.to_vec()
    } else if turn {
        vec![&line.usage]
    } else {
        vec![&line.times]
    };
    let one = assemble(&line.messages, &tails);
    let over = width(&one).saturating_sub(width_);
    if over == 0 {
        return one;
    }
    // Shorten the messages, from their end, with `…` (at least that stays: there was more).
    if line.messages.is_empty() {
        return one;
    }
    let mut left = width(&line.messages).saturating_sub(over).max(1);
    let mut messages = Vec::new();
    for (text, sgr) in &line.messages {
        let n = text.chars().count();
        if n < left {
            messages.push((text.clone(), *sgr));
            left -= n;
        } else {
            let cut: String = text.chars().take(left - 1).collect();
            messages.push((cut + "…", *sgr));
            break;
        }
    }
    assemble(&messages, &tails)
}

/// Where the nodes ended up, in words: `✔ 8 ok, ✘ 1 failed, 1 skipped, of ∑ 10`.
fn ended_words(l: &Load) -> String {
    let skipped = if l.skipped > 0 {
        format!(", {} skipped", l.skipped)
    } else {
        String::new()
    };
    let held = if l.held > 0 {
        format!(", ‖ {} held", l.held)
    } else {
        String::new()
    };
    format!(
        "✔ {} ok, ✘ {} failed{skipped}{held}, of ∑ {}",
        l.done - l.failed - l.skipped - l.held,
        l.failed,
        l.total
    )
}

/// Something is running, queued or still to do (but for `x`, D-122: running only).
fn busy(l: &Load) -> bool {
    if l.draining {
        return l.running + l.stopping > 0 || !l.jobs.is_empty();
    }
    l.done < l.total || l.running + l.queued + l.network() + l.stopping > 0
}

/// A version's end, in parts (text, colour): the mark (`✔`, or `✘` when a node went wrong),
/// then ` 42 nodes (1 failed, 1 skipped) in 3.2s at 14:03:12`; the time if known, the time
/// of day unless empty.
#[allow(clippy::type_complexity)]
pub fn summary(
    total: usize,
    failed: usize,
    skipped: usize,
    waiting: usize,
    held: usize,
    finished: Option<(Duration, &str)>,
) -> (
    (&'static str, Option<&'static str>),
    Vec<(String, Option<&'static str>)>,
) {
    let mark = if failed + skipped == 0 {
        ("✔", Some(style::BOLD_GREEN))
    } else {
        ("✘", Some(style::FAILED))
    };
    let mut rest = vec![(format!(" {}", plural(total, "node", "nodes")), None)];
    let bad: Vec<(String, Option<&'static str>)> = [
        (failed, "failed", style::FAILED),
        (skipped, "skipped", style::SKIPPED),
        (waiting, "waiting", style::SKIPPED),
        (held, "held", style::SKIPPED),
    ]
    .into_iter()
    .filter(|(n, ..)| *n > 0)
    .map(|(n, what, sgr)| (format!("{n} {what}"), Some(sgr)))
    .collect();
    for (i, b) in bad.into_iter().enumerate() {
        rest.push((if i == 0 { " (" } else { ", " }.to_owned(), None));
        rest.push(b);
    }
    if failed + skipped + waiting + held > 0 {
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
        crate::interrupt::stoppable();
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
    let mut cpu_before: Option<(u64, Instant)> = None;
    let mut cpu_rate: Option<f64> = None;
    let mut seen = u64::MAX;
    let started = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if SUSPENDED.load(Ordering::SeqCst) {
            std::thread::sleep(SUSPENDED_POLL);
            continue;
        }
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
                .map(|r| format!("cpu {r:.1}/{cpus} "))
                .unwrap_or_default();
            usage = Some(format!("{cpu}mem {}", crate::format::human(mem)));
        }
        let cols = usize::from(cols).saturating_sub(1);
        // Times and usage take turns, three seconds each, when only one fits (D-136).
        let turn = started.elapsed().as_secs() / TURN % 2 == 1;
        let text = fit(&status.parts(usage.as_deref(), cols, turn), cols);
        {
            let mut o = out.lock();
            if SUSPENDED.load(Ordering::SeqCst) {
                continue;
            }
            // Also after Ctrl-Z, which gave the row back.
            if rows_set != Some(rows) || !ON_SCREEN.load(Ordering::SeqCst) {
                let _ = o.write_all(style::bar_reserve(rows).as_bytes());
                rows_set = Some(rows);
                ON_SCREEN.store(true, Ordering::SeqCst);
            }
            let _ = o.write_all(style::bar_draw(rows, &text).as_bytes());
            let _ = o.flush();
        }
        // Wait for a change, or the next redraw.
        let (m, cv) = &*status.inner;
        let st = m.lock().unwrap_or_else(|e| e.into_inner());
        let active = st.phase.is_some() || st.load.as_ref().is_some_and(busy);
        // While running, redraw just after the clocks move on.
        let wait = if active {
            st.until_tick() + Duration::from_millis(10)
        } else {
            IDLE
        };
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
fn fit(parts: &[Part], width: usize) -> String {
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

/// Stopped by Ctrl-Z, or continued in the background: the terminal is the shell's, nothing is
/// drawn.
static SUSPENDED: AtomicBool = AtomicBool::new(false);
/// How often the drawing thread looks whether it may draw again.
const SUSPENDED_POLL: Duration = Duration::from_millis(200);

/// Leave the terminal to the shell, until [`resume`]. Async-signal-safe.
pub fn suspend() {
    SUSPENDED.store(true, Ordering::SeqCst);
    release_terminal();
}

/// Continued: draw again, if we are in the foreground (`fg`, not `bg`). Async-signal-safe.
pub fn resume() {
    // SAFETY: tcgetpgrp(3) and getpgrp(2) are async-signal-safe.
    if unsafe { libc::tcgetpgrp(libc::STDOUT_FILENO) == libc::getpgrp() } {
        SUSPENDED.store(false, Ordering::SeqCst);
    }
}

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
    use xin_graph::Task;

    fn text(parts: Vec<Part>) -> String {
        parts.into_iter().map(|(t, _)| t).collect()
    }

    fn line(s: &Status, usage: Option<&str>) -> String {
        text(s.parts(usage, 1000, false))
    }

    #[test]
    fn says_what_runs() {
        let s = Status::new(true);
        assert_eq!(line(&s, None), "watching for changes");
        s.phase(Some("running xinfile.py".into()));
        assert_eq!(line(&s, None), "running xinfile.py");
        s.phase(None);
        s.version_started();
        // The clocks count in whole seconds from the version's start (`State::tick`).
        let now = s.read(|st| st.since).unwrap();
        let jobs = vec![
            Task {
                id: "a/slow".to_owned(),
                started: now - Duration::from_secs(62),
                network: false,
                expected: Some(Duration::from_secs(185)),
            },
            Task {
                id: "f".to_owned(),
                started: now,
                network: true,
                expected: None,
            },
        ];
        let l = Load {
            total: 10,
            done: 3,
            failed: 1,
            held: 0,
            skipped: 1,
            running: 1,
            queued: 1,
            deciding: 2,
            downloading: 0,
            fetching: 1,
            netbuilding: 0,
            stopping: 1,
            draining: false,
            jobs,
        };
        s.load(&l);
        let report = s.running_report();
        assert!(report[0].ends_with(" running"), "{report:?}");
        assert_eq!(
            report[1..],
            [
                "    ✔ 1 ok, ✘ 1 failed, 1 skipped, of ∑ 10",
                "    ▸ 1 running · ↓ 3 network (2 looking up, 1 fetching) · ⋯ 1 waiting for CPU/memory · ∘ 2 waiting for inputs",
                "       1:02 of ~3:05  ▸ a/slow",
                "       0:00           ↓ f",
                "    and 1 cancelled job of an earlier version, stopping"
            ]
        );
        assert!(s.busy());
        assert_eq!(
            line(&s, Some("cpu 1.5/8 mem 1.0G")),
            "✔1 ✘1+1 ∑10 │ ▸1 ↓3 ⋯1 ∘2 ↯1 │ 0:00 · 0:00–1:02 │ cpu 1.5/8 mem 1.0G"
        );
        s.load(&Load {
            done: 10,
            running: 0,
            queued: 0,
            deciding: 0,
            fetching: 0,
            stopping: 0,
            jobs: vec![],
            ..l.clone()
        });
        assert!(!s.busy());
        assert!(s.running_report()[0].ends_with(
            " nothing is running: ✔ 8 ok, ✘ 1 failed, 1 skipped, of ∑ 10; watching for changes"
        ));
        assert!(s.failed_report()[0].ends_with(" nothing failed in this version so far"));
        s.settled(
            "a b",
            &xin_graph::Status::Failed {
                why: "\n  exit code 1\nmore".into(),
                ih: None,
                record: None,
                kept: None,
                wall: Duration::from_secs(0),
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
        // Done: nothing live is left, so that group goes; `watching` where the usage was.
        assert_eq!(
            line(&s, Some("cpu 0.1/8 mem 1.0G")),
            "✘ done │ ✔8 ✘1+1 ∑10 │ watching"
        );
        // `x` (D-122): what runs finishes, what waits counts as nothing to do.
        s.load(&Load {
            done: 4,
            running: 1,
            deciding: 0,
            fetching: 0,
            jobs: vec![l.jobs[0].clone()],
            draining: true,
            ..l.clone()
        });
        assert!(s.busy());
        assert!(s.running_report()[0].ends_with(" running, starting nothing new (x)"));
        assert_eq!(
            line(&s, None),
            "x: finishing │ ✔2 ✘1+1 ∑10 │ ▸1 ↓0 ⋯1 ∘4 ↯1 │ 0:00 · 1:02"
        );
        s.load(&Load {
            done: 4,
            running: 0,
            queued: 0,
            deciding: 0,
            fetching: 0,
            stopping: 0,
            jobs: vec![],
            draining: true,
            ..l.clone()
        });
        assert!(!s.busy());
        // What never started stays in sight.
        assert_eq!(
            line(&s, None),
            "stopped (x) │ ✔2 ✘1+1 ∑10 │ ▸0 ↓0 ⋯0 ∘6 │ watching"
        );
        s.load(&Load {
            done: 10,
            running: 0,
            queued: 0,
            deciding: 0,
            fetching: 0,
            stopping: 0,
            jobs: vec![],
            ..l.clone()
        });
        s.broken(Some("xinfile.py failed".into()));
        assert_eq!(
            line(&s, None),
            "✘ done · xinfile.py failed │ ✔8 ✘1+1 ∑10 │ watching"
        );
        s.load(&Load {
            failed: 0,
            skipped: 0,
            total: 1,
            done: 1,
            ..s.read(|st| st.load.clone()).unwrap()
        });
        s.broken(None);
        let (took, at) = s.version_done();
        assert_eq!(at.len(), 8, "{at}");
        assert_eq!(
            line(&s, None),
            format!("✔ done │ ✔1 ✘0 ∑1 │ {} at {at} │ watching", clock(took))
        );
    }

    /// Times and usage take turns when both don't fit; then the messages are cut short.
    #[test]
    fn fits_by_turns() {
        let part = |t: &str| vec![(t.to_owned(), None)];
        let line = Line {
            messages: part("running xinfile.py"),
            counts: vec![part("✔1 ✘0 ∑10"), part("▸2 ↓0 ⋯1 ∘4")],
            times: part("0:42 · 0:03–1:58"),
            usage: part("cpu 1.5/8 mem 1.0G"),
        };
        let at = |w, turn| text(layout(&line, w, turn));
        let all =
            "running xinfile.py │ ✔1 ✘0 ∑10 │ ▸2 ↓0 ⋯1 ∘4 │ 0:42 · 0:03–1:58 │ cpu 1.5/8 mem 1.0G";
        assert_eq!(at(84, false), all);
        assert_eq!(at(84, true), all);
        assert_eq!(
            at(68, false),
            "running xinfile.py │ ✔1 ✘0 ∑10 │ ▸2 ↓0 ⋯1 ∘4 │ 0:42 · 0:03–1:58"
        );
        assert_eq!(
            at(68, true),
            "running xinfile.py │ ✔1 ✘0 ∑10 │ ▸2 ↓0 ⋯1 ∘4 │ cpu 1.5/8 mem 1.0G"
        );
        assert_eq!(
            at(58, false),
            "running xinf… │ ✔1 ✘0 ∑10 │ ▸2 ↓0 ⋯1 ∘4 │ 0:42 · 0:03–1:58"
        );
        // Narrower than the rest: `…` stays, and `fit` cuts the line.
        assert_eq!(
            at(30, false),
            "… │ ✔1 ✘0 ∑10 │ ▸2 ↓0 ⋯1 ∘4 │ 0:42 · 0:03–1:58"
        );
    }

    #[test]
    fn summaries() {
        let text = |((mark, _), rest): ((&str, _), Vec<(String, _)>)| {
            mark.to_owned() + &rest.into_iter().map(|(t, _)| t).collect::<String>()
        };
        let d = Duration::from_millis(3_250);
        assert_eq!(
            text(summary(42, 0, 0, 0, 0, Some((d, "")))),
            "✔ 42 nodes in 3.2s"
        );
        assert_eq!(
            text(summary(42, 1, 0, 0, 0, Some((d, "14:03:12")))),
            "✘ 42 nodes (1 failed) in 3.2s at 14:03:12"
        );
        assert_eq!(
            text(summary(2, 1, 1, 0, 0, None)),
            "✘ 2 nodes (1 failed, 1 skipped)"
        );
        assert_eq!(text(summary(1, 0, 1, 0, 0, None)), "✘ 1 node (1 skipped)");
        assert_eq!(text(summary(3, 0, 0, 0, 2, None)), "✔ 3 nodes (2 held)");
        assert_eq!(
            text(summary(3, 0, 0, 1, 1, None)),
            "✔ 3 nodes (1 waiting, 1 held)"
        );
        assert_eq!(duration(Duration::from_secs(125)), "2m05s");
        assert_eq!(duration(Duration::from_secs(7_380)), "2h03m");
    }

    #[test]
    fn cut_to_width() {
        let parts = vec![
            ("abc".to_owned(), None),
            ("defgh".to_owned(), Some(style::DIM)),
        ];
        assert_eq!(fit(&parts, 5), "abcde");
        assert_eq!(fit(&parts, 100), "abcdefgh");
        assert_eq!(clock(Duration::from_secs(75)), "1:15");
        assert_eq!(clock(Duration::from_secs(3725)), "1:02:05");
    }

    /// Each count alone keeps a version busy; with `x` only what still runs does (D-122).
    #[test]
    fn what_counts_as_busy() {
        let idle = Load {
            total: 3,
            done: 3,
            ..Load::default()
        };
        assert!(!busy(&idle));
        let with = |f: fn(&mut Load)| {
            let mut l = idle.clone();
            f(&mut l);
            let running = busy(&l);
            l.draining = true;
            (running, busy(&l))
        };
        assert_eq!(with(|l| l.done = 2), (true, false));
        assert_eq!(with(|l| l.queued = 1), (true, false));
        assert_eq!(with(|l| l.deciding = 1), (true, false));
        assert_eq!(with(|l| l.running = 1), (true, true));
        assert_eq!(with(|l| l.stopping = 1), (true, true));
        // Counts add up, they don't cancel out.
        let two = |l: &mut Load| (l.running, l.queued, l.stopping) = (1, 1, 1);
        assert_eq!(with(two), (true, true));
        // A download that `x` lets finish is a running task, though no running job.
        let task = |l: &mut Load| {
            l.jobs = vec![Task {
                id: "dl".to_owned(),
                started: Instant::now(),
                network: true,
                expected: None,
            }]
        };
        assert!(with(task).1);

        let s = Status::new(false);
        assert!(!s.watching() && !s.between_versions() && !s.busy());
        s.broken(Some("xinfile.py failed".into()));
        assert!(s.between_versions());
        s.load(&idle);
        assert!(s.between_versions() && !s.busy());
        s.load(&Load { done: 1, ..idle });
        assert!(!s.between_versions() && s.busy());
    }

    /// `f` lists what is blocked and what differs from its pin too, and why.
    #[test]
    fn everything_that_went_wrong_is_listed() {
        let s = Status::new(false);
        let ih = xin_store::Ih::new(xin_store::Digest::of(b"x"));
        s.settled("blocked", &xin_graph::Status::Blocked { ih });
        s.settled(
            "pinned",
            &xin_graph::Status::Differs {
                ih,
                before: Default::default(),
                now: Default::default(),
                record: None,
            },
        );
        for id in ["s1", "s2"] {
            let because = "blocked failed".into();
            s.settled(id, &xin_graph::Status::Skipped { because });
        }
        let r = s.failed_report();
        assert!(
            r[0].ends_with(" failed: 2 job(s) (2 skipped: an input went wrong)"),
            "{r:?}"
        );
        assert!(
            r[1].starts_with("    blocked: conflicting realisations"),
            "{r:?}"
        );
        assert_eq!(
            r[3],
            "    pinned: the network gave other content than its pin"
        );
        assert_eq!(r.len(), 5);
    }

    /// `q` (D-169) shows, and a skipped count only when there is one.
    #[test]
    fn exit_and_all_well() {
        let s = Status::new(true);
        s.exit(true);
        s.load(&Load {
            total: 2,
            done: 2,
            ..Load::default()
        });
        assert_eq!(
            line(&s, None),
            "✔ done · q: then exit │ ✔2 ✘0 ∑2 │ watching"
        );
        assert!(
            s.running_report()[0]
                .ends_with(" nothing is running: ✔ 2 ok, ✘ 0 failed, of ∑ 2; watching for changes")
        );
        s.exit(false);
        assert_eq!(line(&s, None), "✔ done │ ✔2 ✘0 ∑2 │ watching");
    }

    /// The clocks move in whole seconds from the version's start.
    #[test]
    fn clocks_tick_together() {
        let ago = Duration::from_millis(2_500);
        let start = Instant::now().checked_sub(ago).unwrap();
        let st = State {
            since: Some(start),
            ..State::default()
        };
        let ticked = st.tick() - start;
        assert_eq!(ticked.subsec_nanos(), 0);
        assert!(ticked >= Duration::from_secs(2), "{ticked:?}");
        let left = st.until_tick();
        assert!(
            !left.is_zero() && left <= Duration::from_secs(1),
            "{left:?}"
        );
    }

    /// Only one of times and usage there is: no turns. Several messages: the later ones go
    /// first.
    #[test]
    fn shortens_several_messages() {
        let part = |t: &str| (t.to_owned(), None);
        let line = Line {
            messages: vec![part("x: finishing"), part("xinfile.py failed")],
            counts: vec![vec![part("✔1 ✘0 ∑10")]],
            times: vec![part("0:42")],
            usage: vec![],
        };
        let at = |w| text(layout(&line, w, true));
        let all = "x: finishing · xinfile.py failed │ ✔1 ✘0 ∑10 │ 0:42";
        assert_eq!(at(all.chars().count()), all);
        assert_eq!(
            at(all.chars().count() - 6),
            "x: finishing · xinfile.py… │ ✔1 ✘0 ∑10 │ 0:42"
        );
        // One column over: the end of the last message.
        assert_eq!(
            at(all.chars().count() - 1),
            "x: finishing · xinfile.py fail… │ ✔1 ✘0 ∑10 │ 0:42"
        );
    }
}
