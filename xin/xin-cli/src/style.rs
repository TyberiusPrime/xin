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
    let _ = ON.set((
        decide(std::io::stdout().is_terminal()),
        decide(std::io::stderr().is_terminal()),
    ));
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
pub const BOLD_GREEN: &str = "1;32";
pub const CYAN: &str = "36";
pub const BLUE: &str = "34";
pub const DIM: &str = "2";
pub const BOLD: &str = "1";

// Colours by role (D-136): what a job's end, a count or a message means sets its colour, here
// once. Use these, not the palette above, for anything that says how a job ended.
/// Built, the same, ok.
pub const OK: &str = GREEN;
/// Failed, blocked, differs.
pub const FAILED: &str = RED;
/// Skipped because an input went wrong; unchecked.
pub const SKIPPED: &str = YELLOW;
/// Something to heed that isn't an error: a warning, `x: finishing`, a broken change.
pub const WARN: &str = YELLOW;

/// `text` in the colour `sgr`, if `stream` has colour.
pub fn paint(stream: Stream, sgr: &str, text: &str) -> String {
    if on(stream) && !text.is_empty() {
        format!("\x1b[{sgr}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

/// A `---` header line (stdout).
pub fn header(text: &str) -> String {
    paint(Stream::Out, BOLD, text)
}

/// `text` as a link to the file or directory `path` (absolute), if stdout has colour (D-81):
/// an OSC 8 hyperlink, `file://<path>`. No hostname: the path is assumed to be where the
/// terminal's machine sees it too (with one, kitty fetches it over ssh).
pub fn file_link(path: &std::path::Path, text: &str) -> String {
    if !on(Stream::Out) {
        return text.to_owned();
    }
    let spec = std::env::var_os("XIN_LINK_PREFIX")
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let (path, bad) = rewrite(path, &spec);
    for b in bad {
        eprintln!(
            "{} XIN_LINK_PREFIX: {b:?} is not <from>=<to>; ignored",
            warning()
        );
    }
    osc8(&file_url(&path), text)
}

/// `path` with the longest `<from>` of `spec` (`<from>=<to>[:…]`, D-81) it starts with
/// replaced by its `<to>`; and the entries that aren't `<from>=<to>`.
fn rewrite<'s>(path: &std::path::Path, spec: &'s str) -> (std::path::PathBuf, Vec<&'s str>) {
    let mut bad = Vec::new();
    let mut best: Option<(&std::path::Path, &str)> = None;
    for entry in spec.split(':').filter(|e| !e.is_empty()) {
        let Some((from, to)) = entry.split_once('=') else {
            bad.push(entry);
            continue;
        };
        let from = std::path::Path::new(from);
        if path.starts_with(from)
            && best.is_none_or(|(b, _)| from.components().count() > b.components().count())
        {
            best = Some((from, to));
        }
    }
    let path = match best {
        Some((from, to)) => {
            std::path::Path::new(to).join(path.strip_prefix(from).expect("starts with it"))
        }
        None => path.to_owned(),
    };
    (path, bad)
}

fn osc8(url: &str, text: &str) -> String {
    format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\")
}

/// `file://<path>`, the path percent-encoded but for unreserved characters and `/`.
fn file_url(path: &std::path::Path) -> String {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;
    let mut url = "file://".to_owned();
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

// `xin job show` and the other `label  value` views (stdout, D-172): the frame and the long ids recede,
// what tells one job from another stands out.

/// A row's label (`state`, `inputs`), padded to `width`: dim, the padding too.
pub fn label(text: &str, width: usize) -> String {
    let pad = width.saturating_sub(text.chars().count());
    format!("{}{}", paint(Stream::Out, DIM, text), " ".repeat(pad))
}

/// `text` painted by `paint`, padded to `width` after the escapes, so that columns line up.
pub fn pad(text: &str, width: usize, paint: fn(&str) -> String) -> String {
    let n = width.saturating_sub(text.chars().count());
    format!("{}{}", paint(text), " ".repeat(n))
}

/// A snapshot's id (`snap_3101c0e5…`): the 8 digits it goes by bold, the rest dim.
pub fn snap_id(text: &str) -> String {
    let at = text.find('_').map_or(0, |i| i + 1);
    match text.get(at..at + 8) {
        Some(short) if text.len() > at + 8 => format!(
            "{}{}{}",
            &text[..at],
            paint(Stream::Out, BOLD, short),
            faint(&text[at + 8..])
        ),
        _ => text.to_owned(),
    }
}

/// A long id or store path a person rarely reads (`ih_…`, `.xin/store/o/…`): dim.
pub fn faint(text: &str) -> String {
    paint(Stream::Out, DIM, text)
}

/// A job's id where it names the job shown or the job an input comes from: bold.
pub fn job(text: &str) -> String {
    paint(Stream::Out, BOLD, text)
}

/// A job's state in a snapshot (`built`, `failed`, …) in the colour of how it ended.
pub fn state(text: &str) -> String {
    let sgr = match text {
        "built" | "cached" | "known" | "placed" => OK,
        "resolved" | "fetched" | "ingested" | "written" | "referenced" => BLUE,
        "failed" | "blocked" | "differs" => FAILED,
        "skipped" | "superseded" | "interrupted" | "held" | "waiting" => SKIPPED,
        _ => return text.to_owned(),
    };
    paint(Stream::Out, sgr, text)
}

/// How a run ended (`ok`, `exit`, `timeout`, …): `ok` and `adopted` green, the rest red.
pub fn run_status(text: &str) -> String {
    let sgr = match text {
        "ok" | "adopted" => OK,
        _ => FAILED,
    };
    paint(Stream::Out, sgr, text)
}

/// Something about a row to heed (`(not in the store)`, `deleted`): yellow.
pub fn heed(text: &str) -> String {
    paint(Stream::Out, WARN, text)
}

/// A trace line (`xinfile.py:29 -> :31 ->`): its locations cyan, the arrows as they are.
pub fn trace(line: &str) -> String {
    line.split(' ')
        .map(|w| match w {
            "->" | "" => w.to_owned(),
            _ => paint(Stream::Out, CYAN, w),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A build line (stdout): its first word, the job's state, in the state's colour.
pub fn status(line: &str) -> String {
    let (word, rest) = line.split_at(line.find(' ').unwrap_or(line.len()));
    let sgr = match word {
        "built" | "same" => OK,
        "DIFFERS" => FAILED,
        "unchecked" => SKIPPED,
        "cached" | "known" => DIM,
        "FAILED" | "BLOCKED" => FAILED,
        "skipped" => SKIPPED,
        "ingested" | "written" | "referenced" | "fetched" | "nix" | "placed" | "host" => BLUE,
        _ => return line.to_owned(),
    };
    let (rest, conflict) = rest.split_at(rest.find("CONFLICT").unwrap_or(rest.len()));
    format!(
        "{}{}{}",
        paint(Stream::Out, sgr, word),
        faint_hashes(rest),
        paint(Stream::Out, FAILED, conflict)
    )
}

/// The rest of a build line (` <job>  <hash>  0.1s`), the hashes of its first line dim (D-172):
/// the job's id (the first word) stays as it is, and so do the lines below (a `FAILED` block's
/// paths and commands).
fn faint_hashes(rest: &str) -> String {
    let (first, below) = rest.split_at(rest.find('\n').unwrap_or(rest.len()));
    let mut seen_id = false;
    let first = first
        .split(' ')
        .map(|w| {
            if w.is_empty() {
                return w.to_owned();
            }
            if !std::mem::replace(&mut seen_id, true) {
                return w.to_owned();
            }
            match hash_span(w) {
                Some((a, b)) => format!("{}{}{}", &w[..a], faint(&w[a..b]), &w[b..]),
                None => w.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!("{first}{below}")
}

/// Where the hash in a word of a build line is: `af06c01359d3`, `ih_9d970db8f532`,
/// `out=af06c01359d3,` (12 hex digits, as lines shorten them), or a Nix store path; around it
/// only brackets and punctuation (`(…)`, `;`, `,`).
fn hash_span(w: &str) -> Option<(usize, usize)> {
    let a = w.len() - w.trim_start_matches('(').len();
    let b = w.trim_end_matches([')', ';', ',', ':']).len();
    if a >= b {
        return None;
    }
    let core = &w[a..b];
    if core.starts_with("/nix/store/") {
        return Some((a, b));
    }
    let at = core.find('=').map_or(0, |i| i + 1);
    let hex = core[at..]
        .strip_prefix("ih_")
        .or_else(|| core[at..].strip_prefix("oh_"))
        .unwrap_or(&core[at..]);
    (hex.len() == 12
        && hex
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
    .then_some((a + at, b))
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
        xin_py::Level::Warning => ("warning:", WARN),
    };
    let mut lines = text.split('\n');
    let mut out = format!(
        "{} {}",
        paint(Stream::Err, sgr, label),
        lines.next().unwrap_or("")
    );
    for line in lines {
        out.push('\n');
        out.push_str(&location(line));
    }
    out
}

/// `line` with a location (`file:line`, maybe followed by `:`) at its start in cyan.
fn location(line: &str) -> String {
    match location_span(line) {
        Some((a, b)) => format!(
            "{}{}{}",
            &line[..a],
            paint(Stream::Err, CYAN, &line[a..b]),
            &line[b..]
        ),
        None => line.to_owned(),
    }
}

/// Where the location at the start of `line` is, if it starts with one.
fn location_span(line: &str) -> Option<(usize, usize)> {
    let start = line.len() - line.trim_start().len();
    let end = line[start..]
        .find(char::is_whitespace)
        .map_or(line.len(), |i| start + i);
    let word = &line[start..end];
    let (file, n) = word.strip_suffix(':').unwrap_or(word).rsplit_once(':')?;
    (!file.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .then_some((start, end))
}

/// The status line (D-107) on the bottom row of a terminal of `rows` rows: keep that row
/// free and let everything else scroll above it (a scroll region; output of child processes
/// too). The cursor stays where it is.
pub fn bar_reserve(rows: u16) -> String {
    // A newline first, in case the cursor is on the bottom row: it moves up with the text.
    format!("\n\x1b[1A\x1b7\x1b[1;{}r\x1b8", rows.saturating_sub(1))
}

/// Write `text` (fitting one row, maybe painted) on the bottom row, then put the cursor back.
pub fn bar_draw(rows: u16, text: &str) -> String {
    format!("\x1b7\x1b[{rows};1H\x1b[2K{text}\x1b8")
}

/// Undo [`bar_reserve`] and clear the status line (everything below the cursor). Constant:
/// it is written from a signal handler too.
pub const BAR_RELEASE: &[u8] = b"\x1b7\x1b[r\x1b8\x1b[J";

/// `xin:` before an error of the command itself (stderr).
pub fn xin_error() -> String {
    paint(Stream::Err, RED, "xin:")
}

/// `warning:` (stderr).
pub fn warning() -> String {
    paint(Stream::Err, WARN, "warning:")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_never_changes_the_text() {
        // Without init (as in tests, and like a pipe): no colour at all.
        assert_eq!(
            status("built     a/b  1234  0.1s"),
            "built     a/b  1234  0.1s"
        );
        assert_eq!(program_line("hello"), "│ hello");
        assert_eq!(label("ih", 9), "ih       ");
        assert_eq!(pad("built", 9, state), "built    ");
        assert_eq!(snap_id("snap_3101c0e5b9c5"), "snap_3101c0e5b9c5");
        assert_eq!(trace("xinfile.py:29 -> :31 ->"), "xinfile.py:29 -> :31 ->");
        for f in [faint, job, state, run_status, heed] {
            assert_eq!(f("failed"), "failed");
        }
        let m = "conflict\n  declared:\n    xinfile.py:3   x = 1\nxinfile.py:5: two literals";
        assert_eq!(message(xin_py::Level::Error, m), format!("error: {m}"));
    }

    #[test]
    fn links() {
        let p = std::path::Path::new("/home/a b/.xin/store/failed/a7a8fc30/1-x");
        assert_eq!(
            file_url(p),
            "file:///home/a%20b/.xin/store/failed/a7a8fc30/1-x"
        );
        assert_eq!(
            osc8("file://box/x", "x"),
            "\x1b]8;;file://box/x\x1b\\x\x1b]8;;\x1b\\"
        );
        let p = std::path::Path::new("/data/proj/.xin/store");
        let spec = "/data=/mnt/a:/data/proj=/mnt/b:oops:/dat=/never";
        assert_eq!(
            rewrite(p, spec),
            (std::path::PathBuf::from("/mnt/b/.xin/store"), vec!["oops"])
        );
        assert_eq!(
            rewrite(std::path::Path::new("/database/x"), spec).0,
            std::path::PathBuf::from("/database/x")
        );
        assert_eq!(rewrite(p, "").0, p);
        // Without colour (tests, pipes): the text alone.
        assert_eq!(file_link(p, "here"), "here");
    }

    #[test]
    fn hashes() {
        assert_eq!(hash_span("af06c01359d3"), Some((0, 12)));
        assert_eq!(hash_span("(ih_9d970db8f532)"), Some((1, 16)));
        assert_eq!(hash_span("out=af06c01359d3,"), Some((4, 16)));
        assert_eq!(hash_span("/nix/store/abc-x"), Some((0, 16)));
        assert_eq!(hash_span("0.1s"), None);
        assert_eq!(hash_span("downloaded"), None);
        assert_eq!(hash_span("()"), None);
        assert_eq!(hash_span("af06c01359dg"), None);
        assert_eq!(hash_span("af06c01359d3a"), None);
        // The job's id stays, even if it looks like a hash; without colour, the text alone.
        let l = " af06c01359d3  9015ab8e5961  0.0s";
        assert_eq!(faint_hashes(l), l);
        let l = " analyse (ih_9d970db8f532)\n          exit code 2";
        assert_eq!(faint_hashes(l), l);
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
