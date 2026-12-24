//! Errors as `error_stack` reports, shared by all xin crates.
//!
//! A function returns `Result<T, Report<ItsError>>`. The report starts where the error
//! happens: it records that place (`file:line`) and, with `RUST_BACKTRACE=1` or
//! `RUST_LIB_BACKTRACE=1`, a backtrace. Each module the error passes through adds a layer
//! with its own `file:line`.
//!
//! Passing an error on, from a plain error (`io::Error`) or another module's report, is
//! [`Pass::pass`]: `fs::read(p).pass()?`. The new layer is the module's variant holding a
//! [`Passed`] (`StoreError::Io(Passed<io::Error>)`), which carries the message of the error
//! below, so the outermost layer's text is the whole message: `report.to_string()` is what
//! the user is shown, as before reports. [`trace`] shows every layer and the backtrace.

use std::backtrace::{Backtrace, BacktraceStatus};
use std::error::Error;
use std::fmt;
use std::marker::PhantomData;
use std::panic::Location;

use error_stack::FrameKind;
pub use error_stack::{IntoReport, Report};

/// The message of an error of type `E` that a module passed on; the error itself stays in
/// the report, one layer down (`report.downcast_ref::<E>()` finds it).
pub struct Passed<E: ?Sized> {
    message: String,
    from: PhantomData<fn() -> Box<E>>,
}

impl<E: ?Sized> Passed<E> {
    pub fn new(message: String) -> Self {
        Passed {
            message,
            from: PhantomData,
        }
    }
}

impl<E: ?Sized> fmt::Display for Passed<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl<E: ?Sized> fmt::Debug for Passed<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Passed<{}>({:?})",
            std::any::type_name::<E>(),
            self.message
        )
    }
}

impl<E: ?Sized> Error for Passed<E> {}

/// Pass an error on into this module's error type `C`, which says how in its
/// `From<Passed<E>>` (usually a `#[from]` variant).
pub trait Pass<T> {
    /// The type of the error passed on (the context of its report).
    type From: ?Sized;
    fn pass<C>(self) -> Result<T, Report<C>>
    where
        C: From<Passed<Self::From>> + Error + Send + Sync + 'static;
}

impl<T, E: IntoReport> Pass<T> for Result<T, E> {
    type From = E::Context;

    #[track_caller]
    fn pass<C>(self) -> Result<T, Report<C>>
    where
        C: From<Passed<E::Context>> + Error + Send + Sync + 'static,
    {
        // No closure (`map_err`): it would hide the caller's location.
        match self {
            Ok(t) => Ok(t),
            Err(e) => Err(passed(e)),
        }
    }
}

/// [`Pass::pass`] for an error at hand: a plain error or a report.
#[track_caller]
pub fn passed<E: IntoReport, C>(error: E) -> Report<C>
where
    C: From<Passed<E::Context>> + Error + Send + Sync + 'static,
{
    let report = error.into_report();
    let message = report.to_string();
    report.change_context(C::from(Passed::new(message)))
}

/// Pass on a report whose outermost context wraps an error of type `I` (`FetchError::Store`)
/// as `C`'s variant for `I` (`EvalError::Store`): `passed_as::<StoreError, _, _>(report)`.
#[track_caller]
pub fn passed_as<I: ?Sized, E: ?Sized, C>(report: Report<E>) -> Report<C>
where
    C: From<Passed<I>> + Error + Send + Sync + 'static,
{
    let message = report.to_string();
    report.change_context(C::from(Passed::new(message)))
}

/// A result's error as its report's outermost context, for matching on its variant:
/// `matches!(r.as_context(), Err(StoreError::InUse(_)))`.
pub trait AsContext<T, C> {
    fn as_context(&self) -> Result<&T, &C>;
}

impl<T, C: Error + Send + Sync + 'static> AsContext<T, C> for Result<T, Report<C>> {
    fn as_context(&self) -> Result<&T, &C> {
        self.as_ref().map_err(Report::current_context)
    }
}

/// The kind of the I/O error the report began with, if it began with one.
pub fn io_kind<C: ?Sized>(report: &Report<C>) -> Option<std::io::ErrorKind> {
    report
        .downcast_ref::<std::io::Error>()
        .map(std::io::Error::kind)
}

/// The report for showing to someone debugging xin: each layer's message (only where it
/// differs from the layer above) and `file:line`, outermost first, then the backtrace taken
/// where the error began (if one was captured).
pub fn trace<C: ?Sized>(report: &Report<C>) -> String {
    // (file:line, message) per layer, outermost first.
    let mut layers: Vec<(String, String)> = Vec::new();
    let mut location: Option<&Location> = None;
    let mut backtrace: Option<&Backtrace> = None;
    // Frames run from the outermost; a context's location is the attachment just above it.
    for frame in report.frames() {
        match frame.kind() {
            FrameKind::Context(c) => {
                let at = location
                    .take()
                    .map(|l| format!("{}:{}", l.file(), l.line()))
                    .unwrap_or_default();
                layers.push((at, c.to_string()));
            }
            FrameKind::Attachment(_) => {
                if let Some(l) = frame.downcast_ref::<Location>() {
                    location = Some(l);
                } else if let Some(b) = frame.downcast_ref::<Backtrace>() {
                    backtrace = Some(b);
                }
            }
        }
    }
    let mut out = String::new();
    for (i, (at, text)) in layers.iter().enumerate() {
        // A layer that only passed the error on says so; its message is the one below.
        let shown = match layers.get(i + 1) {
            Some((_, below)) if below == text => "(passed on)",
            _ => text.as_str(),
        };
        let mut lines = shown.lines();
        out.push_str(&format!("  at {at}\n    {}\n", lines.next().unwrap_or("")));
        for l in lines {
            out.push_str(&format!("    {l}\n"));
        }
    }
    if let Some(b) = backtrace.filter(|b| b.status() == BacktraceStatus::Captured) {
        out.push_str(&format!("\nbacktrace where it began:\n{b}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, thiserror::Error)]
    enum Inner {
        #[error(transparent)]
        Io(#[from] Passed<std::io::Error>),
    }

    #[derive(Debug, thiserror::Error)]
    enum Outer {
        #[error(transparent)]
        Inner(#[from] Passed<Inner>),
    }

    fn inner() -> Result<(), Report<Inner>> {
        Err(std::io::Error::other("disk on fire")).pass()
    }

    #[test]
    fn passing_on_keeps_the_message_and_every_layer() {
        let r: Report<Outer> = inner().pass().unwrap_err();
        assert_eq!(r.to_string(), "disk on fire");
        assert!(r.downcast_ref::<std::io::Error>().is_some());
        let t = trace(&r);
        assert_eq!(t.matches("  at xin-store/src/report.rs:").count(), 3, "{t}");
        assert_eq!(t.matches("(passed on)").count(), 2, "{t}");
    }

    #[test]
    fn a_layer_with_its_own_message_is_shown_with_it() {
        let r = inner().unwrap_err().change_context(std::fmt::Error);
        let t = trace(&r);
        assert_eq!(t.matches("(passed on)").count(), 1, "{t}");
        assert!(t.contains(&format!("    {}\n", std::fmt::Error)), "{t}");
    }
}
