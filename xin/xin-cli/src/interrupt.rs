//! Ctrl-C while `xin build`, `xin watch` or `xin check` runs (D-107, D-135): the first asks for a clean stop (the
//! running builds are cancelled, the snapshot records what happened, unfinished jobs as
//! `interrupted`), a second one kills xin at once. SIGTERM likewise; SIGHUP and SIGQUIT kill.
//! Whatever kills xin gives the terminal back first (the status line's row, the keys' mode).

use std::sync::atomic::{AtomicBool, Ordering};

/// Set by the first Ctrl-C (or SIGTERM); the evaluator stops when it sees it.
pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Set by `x` (D-122): running jobs finish, nothing new starts. Cleared by `x` again (D-169),
/// and by the evaluator when `xin watch` takes the next version.
pub static DRAIN: AtomicBool = AtomicBool::new(false);

/// Set by `q` in `xin watch` (D-169): end once the current version is done, instead of
/// waiting for the next change. Cleared by `q` again.
pub static EXIT: AtomicBool = AtomicBool::new(false);

const STOPPING: &[u8] = b"\nxin: stopping (Ctrl-C again to kill)\n";

/// Handle the signals from now on.
pub fn install() {
    // SAFETY: installing handlers that only make async-signal-safe calls.
    unsafe {
        for sig in [libc::SIGINT, libc::SIGTERM] {
            libc::signal(sig, on_interrupt as *const () as libc::sighandler_t);
        }
        for sig in [libc::SIGHUP, libc::SIGQUIT] {
            libc::signal(sig, deadly as *const () as libc::sighandler_t);
        }
    }
}

/// Handle Ctrl-Z and `fg` from now on: while xin is stopped the shell has the terminal as it
/// was. For whoever takes the terminal (the status line, and the keys, which come with it).
pub fn stoppable() {
    // SAFETY: installing handlers that only make async-signal-safe calls.
    unsafe {
        libc::signal(libc::SIGTSTP, on_stop as *const () as libc::sighandler_t);
        libc::signal(
            libc::SIGCONT,
            on_continue as *const () as libc::sighandler_t,
        );
    }
}

extern "C" fn on_stop(_: libc::c_int) {
    crate::statusbar::suspend();
    crate::keys::restore();
    // SAFETY: raise(3) is async-signal-safe.
    unsafe { libc::raise(libc::SIGSTOP) };
}

extern "C" fn on_continue(_: libc::c_int) {
    crate::keys::resume();
    crate::statusbar::resume();
}

extern "C" fn on_interrupt(sig: libc::c_int) {
    if INTERRUPTED.swap(true, Ordering::SeqCst) {
        deadly(sig);
        return;
    }
    // The hint is for the person at the terminal; a SIGTERM comes from a program (`xin watch`
    // stopping the build for reads, D-110).
    if sig == libc::SIGINT {
        // SAFETY: write(2) is async-signal-safe; the bytes are static.
        unsafe {
            libc::write(
                libc::STDERR_FILENO,
                STOPPING.as_ptr().cast(),
                STOPPING.len(),
            )
        };
    }
}

/// Give the terminal back, then die of `sig`.
extern "C" fn deadly(sig: libc::c_int) {
    crate::statusbar::release_terminal();
    crate::keys::restore();
    // SAFETY: signal(2) and raise(3) are async-signal-safe.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// Whether a stop was asked for.
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}
