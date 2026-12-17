//! Keys pressed while `xin build`, `xin watch` or `xin check` runs on a terminal (D-107,
//! D-135). The terminal is
//! put in non-canonical mode without echo (a key counts when pressed; Ctrl-C and Ctrl-Z still
//! signal), and given back as it was when xin ends, is stopped or killed by a signal.
//!
//! - Enter: the jobs running now.
//! - `f`: the jobs of the current version that went wrong.
//! - `x`: finish the jobs running now, start no new ones (D-122); then `xin build` and
//!   `xin check` end, `xin watch` waits for the next change.
//! - `?`: the keys.

use std::io::{IsTerminal, Write};
use std::sync::OnceLock;

use crate::statusbar::Status;

/// The terminal's settings before ours, and ours: read from signal handlers (no locks there).
static SAVED: OnceLock<libc::termios> = OnceLock::new();
static OURS: OnceLock<libc::termios> = OnceLock::new();

/// Keys are read while it lives; dropping it gives the terminal its settings back.
pub struct Keys(());

impl Keys {
    /// Read keys from stdin, if it is the terminal we are in the foreground of.
    pub fn start(status: &Status) -> Option<Keys> {
        if !std::io::stdin().is_terminal() {
            return None;
        }
        // SAFETY: plain calls on fd 0; termios is plain data.
        unsafe {
            // In the background, changing the terminal would stop us (SIGTTOU).
            if libc::tcgetpgrp(libc::STDIN_FILENO) != libc::getpgrp() {
                return None;
            }
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut t) != 0 {
                return None;
            }
            let saved = *SAVED.get_or_init(|| t);
            let ours = *OURS.get_or_init(|| {
                let mut o = saved;
                o.c_lflag &= !(libc::ICANON | libc::ECHO);
                o.c_cc[libc::VMIN] = 1;
                o.c_cc[libc::VTIME] = 0;
                o
            });
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &ours) != 0 {
                return None;
            }
            libc::signal(libc::SIGTSTP, on_stop as *const () as libc::sighandler_t);
            libc::signal(
                libc::SIGCONT,
                on_continue as *const () as libc::sighandler_t,
            );
        }
        let status = status.clone();
        // Blocked in read(2) until a key comes; left behind when xin ends.
        let spawned = std::thread::Builder::new()
            .name("xin-keys".into())
            .spawn(move || read_keys(&status));
        if spawned.is_err() {
            restore();
            return None;
        }
        Some(Keys(()))
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        restore();
    }
}

fn read_keys(status: &Status) {
    let mut b = [0u8; 64];
    loop {
        // SAFETY: reading into a buffer of the given size.
        let n = unsafe { libc::read(libc::STDIN_FILENO, b.as_mut_ptr().cast(), b.len()) };
        if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if n <= 0 {
            return;
        }
        let keys = &b[..n as usize];
        // An escape sequence (arrow keys and such) is one key we don't have.
        if keys.first() == Some(&0x1b) {
            continue;
        }
        for &k in keys {
            let report = match k {
                b'\n' | b'\r' => status.running_report(),
                b'f' => status.failed_report(),
                b'x' => drain(status),
                b'?' | b'h' => help(),
                k if k.is_ascii_graphic() || k == b' ' => {
                    vec![format!("--- key {:?}: nothing (? for the keys)", k as char)]
                }
                _ => continue,
            };
            let mut out = std::io::stdout().lock();
            for (i, line) in report.iter().enumerate() {
                let line = if i == 0 {
                    crate::style::header(line)
                } else {
                    line.clone()
                };
                let _ = writeln!(out, "{line}");
            }
            let _ = out.flush();
        }
    }
}

/// `x` (D-122): nothing new starts; what it says.
fn drain(status: &Status) -> Vec<String> {
    use std::sync::atomic::Ordering;
    crate::interrupt::DRAIN.store(true, Ordering::SeqCst);
    let then = if status.watching() {
        "then waiting for the next change"
    } else {
        "then stopping"
    };
    vec![format!(
        "--- x: finishing the jobs running now, starting no new ones; {then}"
    )]
}

/// What `?` says.
fn help() -> Vec<String> {
    [
        "--- keys",
        "    Enter   the jobs running now, and how long each has run",
        "    f       the jobs of this version that went wrong",
        "    x       finish the jobs running now, start no new ones",
        "    ?       these keys, and what the status line's marks mean",
        "    Ctrl-C  stop",
        "--- the status line",
        "    ✔ ok   ✘ failed (+ skipped)   ∑ all nodes",
        "    ▸ running   ↓ network: looking up, downloading, fetching, netbuilding",
        "    ⋯ waiting for CPU/memory   ∘ waiting for inputs   ↯ earlier version, stopping",
        "    4:10 · 0:03–1:58   this build so far · ages of the newest and oldest running job",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Give the terminal its settings back. Async-signal-safe.
pub fn restore() {
    if let Some(t) = SAVED.get() {
        // SAFETY: tcsetattr(3) is async-signal-safe; `t` lives for the program.
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, t) };
    }
}

/// Ctrl-Z: the shell gets the terminal as it was, then we stop.
extern "C" fn on_stop(_: libc::c_int) {
    restore();
    // SAFETY: raise(3) is async-signal-safe.
    unsafe { libc::raise(libc::SIGSTOP) };
}

/// Back in the foreground: our settings again.
extern "C" fn on_continue(_: libc::c_int) {
    // SAFETY: as in `restore`. In the background (`bg`), tcgetpgrp tells, and nothing is done.
    unsafe {
        if libc::tcgetpgrp(libc::STDIN_FILENO) == libc::getpgrp()
            && let Some(t) = OURS.get()
        {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, t);
        }
    }
}
