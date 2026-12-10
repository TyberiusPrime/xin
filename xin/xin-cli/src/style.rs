//! Terminal colour (D-77): the only place escape codes are written. Colour never changes the
//! text, only wraps parts of it, so output without colour (pipes, logs, tests) reads the same.
//!
//! On when the stream is a terminal (and `TERM` isn't `dumb`); `NO_COLOR` turns it off,
//! `CLICOLOR_FORCE` on; `--color` decides over both.

use std::io::IsTerminal;
use std::sync::OnceLock;

/// `--color`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum When {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Out,
    Err,
}

/// Colour on stdout, on stderr.
static ON: OnceLock<(bool, bool)> = OnceLock::new();

/// Decide, once, at the start.
pub fn init(when: When) {
    let env_on = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0");
    let decide = |tty: bool| match when {
        When::Always => true,
        When::Never => false,
        When::Auto if env_on("NO_COLOR") => false,
        When::Auto if env_on("CLICOLOR_FORCE") => true,
        When::Auto => tty && std::env::var_os("TERM").is_none_or(|t| t != "dumb"),
    };
    let _ = ON.set((decide(std::io::stdout().is_terminal()), decide(std::io::stderr().is_terminal())));
}

fn on(stream: Stream) -> bool {
    let (out, err) = ON.get().copied().unwrap_or((false, false));
    match stream {
        Stream::Out => out,
        Stream::Err => err,
    }
}

/// `--color` for a child `xin` whose output goes where ours does: our decision for stdout.
pub fn child_arg() -> &'static str {
    if on(Stream::Out) { "always" } else { "never" }
}

pub const RED: &str = "1;31";
pub const YELLOW: &str = "1;33";
pub const GREEN: &str = "32";
pub const CYAN: &str = "36";
pub const BLUE: &str = "34";
pub const DIM: &str = "2";
pub const BOLD: &str = "1";

/// `text` in the colour `sgr`, if `stream` has colour.
pub fn paint(stream: Stream, sgr: &str, text: &str) -> String {
    if on(stream) && !text.is_empty() { format!("\x1b[{sgr}m{text}\x1b[0m") } else { text.to_owned() }
}

/// A `---` header line (stdout).
pub fn header(text: &str) -> String {
    paint(Stream::Out, BOLD, text)
}

/// `text` as a link to the file or directory `path` (absolute), if stdout has colour (D-81):
/// an OSC 8 hyperlink, `file://<hostname><path>`.
pub fn file_link(path: &std::path::Path, text: &str) -> String {
    if !on(Stream::Out) {
        return text.to_owned();
    }
    let host = fs_err::read_to_string("/proc/sys/kernel/hostname").map(|h| h.trim().to_owned()).unwrap_or_default();
    osc8(&file_url(&host, path), text)
}

fn osc8(url: &str, text: &str) -> String {
    format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\")
}

/// `file://<host><path>`, the path percent-encoded but for unreserved characters and `/`.
fn file_url(host: &str, path: &std::path::Path) -> String {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;
    let mut url = format!("file://{host}");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            url.push(b as char);
        } else {
            let _ = write!(url, "%{b:02X}");
        }
    }
    url
}

/// A line that only says what xin is doing now (stdout), like `watching for changes`: dim.
pub fn quiet(text: &str) -> String {
    paint(Stream::Out, DIM, text)
}

/// A build line (stdout): its first word, the job's state, in the state's colour.
pub fn status(line: &str) -> String {
    let (word, rest) = line.split_at(line.find(' ').unwrap_or(line.len()));
    let sgr = match word {
        "built" => GREEN,
        "cached" => DIM,
        "FAILED" | "BLOCKED" => RED,
        "skipped" => YELLOW,
        "ingested" | "referenced" | "fetched" | "nix" | "placed" => BLUE,
        _ => return line.to_owned(),
    };
    let rest = match rest.find("CONFLICT") {
        Some(i) => format!("{}{}", &rest[..i], paint(Stream::Out, RED, &rest[i..])),
        None => rest.to_owned(),
    };
    format!("{}{rest}", paint(Stream::Out, sgr, word))
}

/// A line the graph program printed (stderr): behind a gutter, so that it is told apart
/// from xin's own output also without colour.
pub fn program_line(line: &str) -> String {
    format!("{}{line}", paint(Stream::Err, DIM, "│ "))
}

/// An error or warning (stderr): `error: <text>`, the label in colour, and in the lines
/// below, a location at their start (`xinfile.py:4`) in cyan.
pub fn message(level: xin_py::Level, text: &str) -> String {
    let (label, sgr) = match level {
        xin_py::Level::Error => ("error:", RED),
        xin_py::Level::Warning => ("warning:", YELLOW),
    };
    let mut lines = text.split('\n');
    let mut out = format!("{} {}", paint(Stream::Err, sgr, label), lines.next().unwrap_or(""));
    for line in lines {
        out.push('\n');
        out.push_str(&location(line));
    }
    out
}

/// `line` with a location (`file:line`, maybe followed by `:`) at its start in cyan.
fn location(line: &str) -> String {
    match location_span(line) {
        Some((a, b)) => format!("{}{}{}", &line[..a], paint(Stream::Err, CYAN, &line[a..b]), &line[b..]),
        None => line.to_owned(),
    }
}

/// Where the location at the start of `line` is, if it starts with one.
fn location_span(line: &str) -> Option<(usize, usize)> {
    let start = line.len() - line.trim_start().len();
    let end = line[start..].find(char::is_whitespace).map_or(line.len(), |i| start + i);
    let word = &line[start..end];
    let (file, n) = word.strip_suffix(':').unwrap_or(word).rsplit_once(':')?;
    (!file.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).then_some((start, end))
}

/// `xin:` before an error of the command itself (stderr).
pub fn xin_error() -> String {
    paint(Stream::Err, RED, "xin:")
}

/// `warning:` (stderr).
pub fn warning() -> String {
    paint(Stream::Err, YELLOW, "warning:")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_never_changes_the_text() {
        // Without init (as in tests, and like a pipe): no colour at all.
        assert_eq!(status("built     a/b  1234  0.1s"), "built     a/b  1234  0.1s");
        assert_eq!(program_line("hello"), "│ hello");
        let m = "conflict\n  declared:\n    xinfile.py:3   x = 1\nxinfile.py:5: two literals";
        assert_eq!(message(xin_py::Level::Error, m), format!("error: {m}"));
    }

    #[test]
    fn links() {
        let p = std::path::Path::new("/home/a b/.xin/store/failed/a7a8fc30/1-x");
        assert_eq!(file_url("box", p), "file://box/home/a%20b/.xin/store/failed/a7a8fc30/1-x");
        assert_eq!(osc8("file://box/x", "x"), "\x1b]8;;file://box/x\x1b\\x\x1b]8;;\x1b\\");
        // Without colour (tests, pipes): the text alone.
        assert_eq!(file_link(p, "here"), "here");
    }

    #[test]
    fn locations() {
        assert_eq!(location_span("    xinfile.py:3   x = 1"), Some((4, 16)));
        assert_eq!(location_span("xinfile.py:5: two literals"), Some((0, 13)));
        assert_eq!(location_span("    lib/qc.py:12"), Some((4, 16)));
        assert_eq!(location_span("  declared:"), None);
        assert_eq!(location_span("http://x"), None);
        assert_eq!(location_span(""), None);
    }
}
