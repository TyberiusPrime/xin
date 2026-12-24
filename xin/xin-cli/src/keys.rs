//! Keys pressed while `xin build`, `xin watch` or `xin check` runs on a terminal (D-107,
//! D-135). The terminal is
//! put in non-canonical mode without echo (a key counts when pressed; Ctrl-C and Ctrl-Z still
//! signal), and given back as it was when xin ends, is stopped or killed by a signal.
//!
//! - Enter: the jobs running now.
//! - `f`: the jobs of the current version that went wrong.
//! - `x`: finish the jobs running now, start no new ones (D-122); then `xin build` and
//!   `xin check` end, `xin watch` waits for the next change. `x` again: carry on (D-169).
//! - `q` (`xin watch`, D-169): end once the current version is done (with `x`: once the jobs
//!   running now are), instead of waiting for the next change. `q` again: keep watching.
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
        for k in pressed(&b[..n as usize]) {
            let report = match k {
                b'\n' | b'\r' => status.running_report(),
                b'f' => status.failed_report(),
                b'x' => drain(status),
                b'q' if status.watching() => quit(status),
                b'?' | b'h' => help(status.watching()),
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

/// The keys in what the terminal sent, without escape sequences (arrow keys and such: keys we
/// don't have). A sequence is taken to end with what was read.
fn pressed(mut sent: &[u8]) -> Vec<u8> {
    let mut keys = Vec::new();
    while let [first, rest @ ..] = sent {
        sent = match (first, rest) {
            // CSI: parameters, then a final byte from `@` to `~`.
            (0x1b, [b'[', rest @ ..]) => {
                let end = rest.iter().position(|b| (0x40..=0x7e).contains(b));
                end.map_or(&[], |i| &rest[i + 1..])
            }
            // SS3 and one byte; Alt and a key.
            (0x1b, [b'O', _, rest @ ..] | [_, rest @ ..]) => rest,
            _ => {
                if *first != 0x1b {
                    keys.push(*first);
                }
                rest
            }
        };
    }
    keys
}

/// `x` (D-122): nothing new starts, or (again, D-169) work goes on; what it says.
fn drain(status: &Status) -> Vec<String> {
    use std::sync::atomic::Ordering;
    let on = !crate::interrupt::DRAIN.fetch_xor(true, Ordering::SeqCst);
    let line = if on {
        let then = if !status.watching() {
            "then stopping"
        } else if crate::interrupt::EXIT.load(Ordering::SeqCst) {
            "then exiting (q)"
        } else {
            "then waiting for the next change"
        };
        format!(
            "--- x: finishing the jobs running now, starting no new ones; {then} (x again: carry on)"
        )
    } else if status.watching() && status.between_versions() {
        "--- x off: this version has stopped already; the next change starts the next one"
            .to_owned()
    } else {
        "--- x off: starting new jobs again".to_owned()
    };
    vec![line]
}

/// `q` in `xin watch` (D-169): end once the current version is done, or (again) keep
/// watching; what it says.
fn quit(status: &Status) -> Vec<String> {
    use std::sync::atomic::Ordering;
    let on = !crate::interrupt::EXIT.fetch_xor(true, Ordering::SeqCst);
    status.exit(on);
    let line = if !on {
        "--- q off: watching for changes after this version"
    } else if status.between_versions() {
        "--- q: exiting"
    } else if crate::interrupt::DRAIN.load(Ordering::SeqCst) {
        "--- q: finishing the jobs running now, then exiting (q again: keep watching)"
    } else {
        "--- q: finishing this version, then exiting (q again: keep watching)"
    };
    vec![line.to_owned()]
}

/// What `?` says; `q` only in `xin watch`.
fn help(watching: bool) -> Vec<String> {
    let mut keys = vec![
        "--- keys",
        "    Enter   the jobs running now, how long each has run and is expected to",
        "    f       the jobs of this version that went wrong",
        "    x       finish the jobs running now, start no new ones (again: carry on)",
    ];
    if watching {
        keys.push("    q       finish this version, then exit (again: keep watching)");
    }
    keys.extend([
        "    ?       these keys, and what the status line's marks mean",
        "    Ctrl-C  stop",
        "--- the status line",
        "    ✔ ok   ✘ failed (+ skipped)   ∑ all nodes",
        "    ▸ running   ↓ network: looking up, downloading, fetching, netbuilding",
        "    ⋯ waiting for CPU/memory   ∘ waiting for inputs   ↯ earlier version, stopping",
        "    4:10 · 0:03–1:58   this build so far · ages of the newest and oldest running job",
    ]);
    keys.into_iter().map(str::to_owned).collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_sequences_are_no_keys() {
        for (sent, keys) in [
            ("fx", "fx"),
            ("\x1b[A", ""),
            ("a\x1b[1;5Cb", "ab"),
            ("\x1bOPq", "q"),
            ("\x1bfz", "z"),
            // Escape itself, and sequences cut short.
            ("\x1b", ""),
            ("x\x1b[", "x"),
            ("x\x1b[15", "x"),
            ("x\x1bO", "x"),
        ] {
            assert_eq!(pressed(sent.as_bytes()), keys.as_bytes(), "{sent:?}");
        }
    }
}
