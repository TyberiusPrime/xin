//! The CLI's errors: a [`Report`] of a [`CliError`], which is the message shown to the user.
//! Errors from the libraries come in with `.pass()`, keeping their layers below (see
//! `xin_store::report`); the CLI's own are made with [`err!`](crate::err).

use std::fmt;

use xin_store::report::IntoReport;
use xin_store::{Passed, Report};

/// What went wrong, in words for the user.
#[derive(Debug)]
pub struct CliError(pub String);

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CliError {}

impl<E: ?Sized> From<Passed<E>> for CliError {
    fn from(p: Passed<E>) -> Self {
        CliError(p.to_string())
    }
}

pub(crate) type Res<T> = Result<T, Report<CliError>>;

/// A new error report with a `format!` message, starting here.
#[macro_export]
macro_rules! err {
    ($($arg:tt)*) => {
        ::xin_store::Report::new($crate::error::CliError(format!($($arg)*)))
    };
}

/// Say more about an error (a plain one or a report), as a new layer above it:
/// `.wrap(|e| format!("{path}: {e}"))?`, where `e` is the error's message.
pub(crate) trait Wrap<T> {
    fn wrap(self, message: impl FnOnce(&str) -> String) -> Res<T>;
}

impl<T, E: IntoReport> Wrap<T> for Result<T, E> {
    #[track_caller]
    fn wrap(self, message: impl FnOnce(&str) -> String) -> Res<T> {
        match self {
            Ok(t) => Ok(t),
            Err(e) => {
                let report = e.into_report();
                let why = message(&report.to_string());
                Err(report.change_context(CliError(why)))
            }
        }
    }
}

/// An error for a missing value: `x.context("no x")?`.
pub(crate) trait Context<T> {
    fn context(self, message: impl fmt::Display) -> Res<T>;
    fn with_context<M: fmt::Display>(self, message: impl FnOnce() -> M) -> Res<T>;
}

impl<T> Context<T> for Option<T> {
    #[track_caller]
    fn context(self, message: impl fmt::Display) -> Res<T> {
        match self {
            Some(t) => Ok(t),
            None => Err(Report::new(CliError(message.to_string()))),
        }
    }

    #[track_caller]
    fn with_context<M: fmt::Display>(self, message: impl FnOnce() -> M) -> Res<T> {
        match self {
            Some(t) => Ok(t),
            None => Err(Report::new(CliError(message().to_string()))),
        }
    }
}

/// After an error's message: its trace, if asked for (see [`show_trace`]).
pub(crate) fn print_trace<C: ?Sized>(report: &Report<C>) {
    if show_trace() {
        eprintln!(
            "\nerror trace (outermost first):\n{}",
            xin_store::report::trace(report)
        );
    }
}

/// Whether to show the trace of an error (each layer's `file:line`, and the backtrace): when
/// asked for backtraces, as Rust's own `RUST_BACKTRACE=1` or `RUST_LIB_BACKTRACE=1`.
pub(crate) fn show_trace() -> bool {
    ["RUST_LIB_BACKTRACE", "RUST_BACKTRACE"]
        .iter()
        .find_map(std::env::var_os)
        .is_some_and(|v| v != "0")
}
