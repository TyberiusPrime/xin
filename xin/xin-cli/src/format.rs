//! How xin's output reads: status lines (`<outcome><padding><message>`, D-78) and the blocks
//! under them, wrapped to the terminal with the continuation indented; and the small
//! formatters the commands share (hash prefixes, sizes, durations, times, counts).

use std::collections::BTreeMap;
use std::os::fd::AsRawFd;
use std::time::Duration;

use xin_store::{Id, Oh, Snap};

pub(crate) use xin_store::history::utc;

/// The width of the outcome's column (`FAILED    `): the message, and every line under it,
/// starts here.
pub(crate) const INDENT: usize = 10;

/// A status line: `<outcome>`, padded to [`INDENT`] (at least one space), then `message`.
/// Its further lines, and a wrapped one, are indented to the message.
pub(crate) fn status(outcome: &str, message: &str) -> String {
    Block::new(outcome, message).finish()
}

/// A status line and a report under it: every line indented to the message's column, and
/// `name: value` fields whose value's further lines line up under its first. On a terminal,
/// a line too long for it wraps at a space, its continuation indented the same way.
pub(crate) struct Block {
    text: String,
    width: Option<usize>,
}

impl Block {
    pub(crate) fn new(outcome: &str, message: &str) -> Block {
        Block::with_width(outcome, message, terminal_width())
    }

    /// [`Block::new`] for a terminal `width` wide (`None`: no wrapping).
    pub(crate) fn with_width(outcome: &str, message: &str, width: Option<usize>) -> Block {
        let mut b = Block {
            text: String::new(),
            width,
        };
        let pad = (INDENT - 1).max(outcome.chars().count());
        let (first, rest) = message.split_once('\n').unwrap_or((message, ""));
        b.push(&format!("{outcome:<pad$} {first}"), INDENT);
        b.indented(rest);
        b
    }

    /// Text, each line indented (blank lines stay empty).
    pub(crate) fn indented(&mut self, text: &str) {
        self.lines(INDENT, text);
    }

    /// `name: value`, the value's further lines aligned under its first.
    pub(crate) fn field(&mut self, name: &str, value: &str) {
        let (first, rest) = value.split_once('\n').unwrap_or((value, ""));
        let at = INDENT + name.chars().count() + 2;
        self.push(&format!("{}{name}: {first}", " ".repeat(INDENT)), at);
        self.lines(at, rest);
    }

    /// [`Block::field`], if there is a value.
    pub(crate) fn optional_field(&mut self, name: &str, value: Option<impl AsRef<str>>) {
        if let Some(v) = value {
            self.field(name, v.as_ref());
        }
    }

    /// Lines of a log, behind a gutter (a wrapped one keeps it).
    pub(crate) fn quoted(&mut self, lines: &[String]) {
        for l in lines {
            let line = format!("{}│ {l}", " ".repeat(INDENT));
            for (i, part) in wrap(&line, INDENT + 2, self.width).into_iter().enumerate() {
                self.newline();
                match i {
                    0 => self.text.push_str(&part),
                    _ => {
                        self.text.push_str(&" ".repeat(INDENT));
                        self.text.push_str("│ ");
                        self.text.push_str(&part[INDENT + 2..]);
                    }
                }
            }
        }
    }

    fn lines(&mut self, indent: usize, text: &str) {
        for l in text.lines() {
            match l.is_empty() {
                true => self.newline(),
                false => self.push(&format!("{}{l}", " ".repeat(indent)), indent),
            }
        }
    }

    /// One line, wrapped, its continuation at `hang`.
    fn push(&mut self, line: &str, hang: usize) {
        for part in wrap(line, hang, self.width) {
            self.newline();
            self.text.push_str(&part);
        }
    }

    /// Start a line (the status line starts the block).
    fn newline(&mut self) {
        if !self.text.is_empty() {
            self.text.push('\n');
        }
    }

    pub(crate) fn finish(self) -> String {
        self.text
    }
}

/// `line` in pieces at most `width` characters wide, broken at spaces; every piece after the
/// first is indented to `hang`. A word longer than a line stays whole. Without a width, the
/// line as it is.
pub(crate) fn wrap(line: &str, hang: usize, width: Option<usize>) -> Vec<String> {
    let Some(width) = width.filter(|w| *w > hang + 10) else {
        return vec![line.to_owned()];
    };
    let mut out = Vec::new();
    let mut rest = line.to_owned();
    let mut indent = 0;
    loop {
        let chars: Vec<(usize, char)> = rest.char_indices().collect();
        if indent + chars.len() <= width {
            out.push(format!("{}{rest}", " ".repeat(indent)));
            return out;
        }
        // The last space that leaves a piece within the width, past the indentation.
        let limit = width - indent;
        // Not inside the indentation, nor (on the first line) between the outcome and the
        // message: a break there would leave the outcome alone on its line.
        let start = match out.is_empty() {
            true => hang.min(chars.len()),
            false => chars.iter().position(|(_, c)| *c != ' ').unwrap_or(0),
        };
        // A space is a break, unless right before an arrow (`a -> b`): that ends the line.
        let breaks = |i: usize| chars[i].1 == ' ' && !rest[chars[i].0..].starts_with(" ->");
        let cut = (0..=limit.min(chars.len() - 1))
            .rev()
            .find(|&i| breaks(i))
            .filter(|i| *i > start)
            // No room: break at the first space after it, the long word whole.
            .or_else(|| (limit.max(start + 1)..chars.len()).find(|&i| breaks(i)));
        let Some(cut) = cut else {
            out.push(format!("{}{rest}", " ".repeat(indent)));
            return out;
        };
        let at = chars[cut].0;
        out.push(format!("{}{}", " ".repeat(indent), rest[..at].trim_end()));
        rest = rest[at..].trim_start().to_owned();
        indent = hang;
        if rest.is_empty() {
            return out;
        }
    }
}

/// How wide a column of job ids is (D-173): as the longest id, so that a table is no wider than
/// it needs to be. On a terminal, at most what leaves `rest` columns for what follows `lead` and
/// the id (and at least 16): [`id_cell`] gives a longer id a line of its own. In a pipe, as wide
/// as the longest id, each job on one line.
pub(crate) fn id_width<'a>(
    ids: impl IntoIterator<Item = &'a str>,
    lead: usize,
    rest: usize,
) -> usize {
    let longest = ids
        .into_iter()
        .map(|i| i.chars().count())
        .max()
        .unwrap_or(0);
    match terminal_width() {
        Some(w) => longest.min(w.saturating_sub(lead + 1 + rest).max(16)),
        None => longest,
    }
}

/// `lead` (`  `, `+ `), `id` bold and padded to `width`, a space: where the rest of its line
/// starts. An id longer than `width` is alone on its line, and the rest starts below, in the
/// column.
pub(crate) fn id_cell(lead: &str, id: &str, width: usize) -> String {
    if id.chars().count() <= width {
        format!("{lead}{} ", crate::style::pad(id, width, crate::style::job))
    } else {
        format!(
            "{lead}{}\n{} ",
            crate::style::job(id),
            " ".repeat(lead.chars().count() + width)
        )
    }
}

/// The width of the terminal stdout is, if it is one.
fn terminal_width() -> Option<usize> {
    // SAFETY: TIOCGWINSZ fills a winsize; the fd is stdout's.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::ioctl(std::io::stdout().as_raw_fd(), libc::TIOCGWINSZ, &mut ws) };
    (r == 0 && ws.ws_col > 0).then_some(ws.ws_col as usize)
}

/// A hash as the output shows it: its first 12 hex digits.
pub(crate) fn short(id: &(impl Into<Id> + Copy)) -> String {
    (*id).into().digest.to_hex()[..12].to_owned()
}

/// A snapshot as `xin snapshot list` shows it: 8 hex digits, which every command accepts.
pub(crate) fn snap8(snap: &Snap) -> String {
    snap.digest.to_hex()[..8].to_owned()
}

/// A job's outputs: the hash for a single `out`, else `name=hash` each.
pub(crate) fn outs(o: &BTreeMap<String, Oh>) -> String {
    match o.iter().collect::<Vec<_>>()[..] {
        [(name, oh)] if name == "out" => short(oh),
        ref all => all
            .iter()
            .map(|(n, oh)| format!("{n}={}", short(*oh)))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// `1 node`, `2 nodes`.
pub(crate) fn plural(n: usize, one: &str, more: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { more })
}

pub(crate) use xin_store::human;

/// A transfer: its size and speed, `881.2 MiB at 3.6 MiB/s`.
pub(crate) fn rate(bytes: u64, took: Duration) -> String {
    let per_s = bytes as f64 / took.as_secs_f64().max(1e-3);
    format!("{} at {}/s", human(bytes), human(per_s as u64))
}

/// How long something took: `0.4s`, `12.3s`, `4m05s`, `2h03m`.
pub(crate) fn duration(d: Duration) -> String {
    // As it is shown: 59.96 s would be `60.0s`.
    if d.as_secs_f64() < 59.95 {
        return format!("{:.1}s", d.as_secs_f64());
    }
    let s = d.as_secs().max(60);
    match s {
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    }
}

/// An elapsed time as a clock shows it: `m:ss`, or `h:mm:ss`.
pub(crate) fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// Microseconds as seconds: `1.5s`.
pub(crate) fn secs(us: u64) -> String {
    format!("{:.1}s", us as f64 / 1e6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_columns() {
        // In tests stdout is no terminal: as wide as the longest id.
        assert_eq!(id_width(["a", "sample/s12", "b/c"], 2, 44), 10);
        assert_eq!(id_cell("  ", "a/b", 6), "  a/b    ");
        // Too long for the column: alone, and the rest starts below, in the column.
        assert_eq!(
            id_cell("+ ", "count/shuffled/count", 8),
            "+ count/shuffled/count\n           "
        );
    }

    #[test]
    fn rates() {
        assert_eq!(
            rate(3 << 20, Duration::from_secs(2)),
            "3.0 MiB at 1.5 MiB/s"
        );
        // Too fast to time: no division by zero.
        assert_eq!(rate(1000, Duration::ZERO), "1000 B at 976.6 KiB/s");
    }

    #[test]
    fn outputs_and_seconds() {
        let oh = |c: &str| Oh::parse(&format!("oh_{}", c.repeat(64))).unwrap();
        let one = |n: &str| BTreeMap::from([(n.to_owned(), oh("a"))]);
        assert_eq!(outs(&one("out")), "aaaaaaaaaaaa");
        assert_eq!(outs(&one("bam")), "bam=aaaaaaaaaaaa");
        let mut two = one("out");
        two.insert("log".into(), oh("b"));
        assert_eq!(outs(&two), "log=bbbbbbbbbbbb out=aaaaaaaaaaaa");
        assert_eq!(secs(1_540_000), "1.5s");
    }

    /// Where a line just fits, just doesn't, and where it can't be broken.
    #[test]
    fn wrapping_at_the_edges() {
        let w = |line, width| wrap(line, 2, Some(width));
        assert_eq!(w("a bbbb cccc dddd", 16), ["a bbbb cccc dddd"]);
        assert_eq!(w("a bbbb cccc dddd", 15), ["a bbbb cccc", "  dddd"]);
        assert_eq!(w("a bbbbb ccccccc dddd", 15), ["a bbbbb ccccccc", "  dddd"]);
        // The continuation has its indentation in the width.
        assert_eq!(
            w("aaaa bbbb cccc dddddd eeeeee ffff", 15),
            ["aaaa bbbb cccc", "  dddddd eeeeee", "  ffff"]
        );
        // Too narrow to wrap at all; one column more is enough.
        assert_eq!(w("aaaa bbbb cccc", 12), ["aaaa bbbb cccc"]);
        assert_eq!(w("aaaa bbbb cccc", 13), ["aaaa bbbb", "  cccc"]);
        // A word longer than the line stays whole.
        assert_eq!(
            w("aaaa bbbbbbbbbbbbbbbbbbbb cc", 15),
            ["aaaa", "  bbbbbbbbbbbbbbbbbbbb", "  cc"]
        );
    }

    #[test]
    fn status_lines() {
        assert_eq!(status("built", "a  0.1s"), "built     a  0.1s");
        assert_eq!(status("referenced", "a"), "referenced a");
        assert_eq!(status("FAILED", "a\nwhy"), "FAILED    a\n          why");
    }

    #[test]
    fn blocks() {
        let mut b = Block::with_width("FAILED", "j", None);
        b.indented("exit code 2\n\nmore");
        b.field("trace", "a.py:3 -> :1 ->\nb.py:2");
        b.optional_field("outputs", None::<&str>);
        b.optional_field("script", Some("x"));
        b.quoted(&["log".to_owned()]);
        assert_eq!(
            b.finish(),
            "FAILED    j\n          exit code 2\n\n          more\n          trace: a.py:3 -> :1 ->\n                 b.py:2\n          script: x\n          │ log"
        );
    }

    #[test]
    fn wrapping() {
        let line = "skipped   test (trace: x.py:115 -> :112 -> :109): its input failed";
        assert_eq!(
            wrap(line, INDENT, Some(40)),
            [
                "skipped   test (trace: x.py:115 ->",
                "          :112 -> :109): its input",
                "          failed"
            ]
        );
        assert_eq!(wrap(line, INDENT, None), [line]);
        // Never right before an arrow: it ends the line.
        assert_eq!(
            wrap(
                "skipped   t (trace: x.py:16 -> :19 -> :24): failed",
                INDENT,
                Some(38)
            ),
            [
                "skipped   t (trace: x.py:16 -> :19 ->",
                "          :24): failed"
            ]
        );
        assert_eq!(wrap("short", INDENT, Some(40)), ["short"]);
        // A word longer than the line stays whole.
        let long = format!("FAILED    {} after", "x".repeat(50));
        assert_eq!(
            wrap(&long, INDENT, Some(40)),
            [
                format!("FAILED    {}", "x".repeat(50)),
                "          after".to_owned()
            ]
        );
        let mut b = Block::with_width("FAILED", "j", Some(30));
        b.field("stderr", "one two three four five six seven");
        b.quoted(&["aaaa bbbb cccc dddd eeee ffff".to_owned()]);
        assert_eq!(
            b.finish(),
            "FAILED    j\n          stderr: one two\n                  three four\n                  five six\n                  seven\n          │ aaaa bbbb cccc\n          │ dddd eeee ffff"
        );
    }

    #[test]
    fn durations() {
        assert_eq!(duration(Duration::from_secs(125)), "2m05s");
        assert_eq!(duration(Duration::from_secs(7_380)), "2h03m");
        assert_eq!(clock(Duration::from_secs(3_725)), "1:02:05");
    }

    /// What is shown never reaches the next unit: no `60.0s`, no `1024.0 KiB`.
    #[test]
    fn rounding_carries_into_the_next_unit() {
        let d = |ms| duration(Duration::from_millis(ms));
        assert_eq!((d(59_900), d(59_949)), ("59.9s".into(), "59.9s".into()));
        assert_eq!((d(59_960), d(60_000)), ("1m00s".into(), "1m00s".into()));
        assert_eq!(
            (human(1023), human(1024)),
            ("1023 B".into(), "1.0 KiB".into())
        );
        assert_eq!(human((1 << 20) - 1), "1.0 MiB");
        assert_eq!(human((1 << 20) - 103), "1023.9 KiB");
        assert_eq!(human((1 << 30) - 1), "1.0 GiB");
        assert_eq!(human(2048 << 40), "2048.0 TiB");
    }
}
