//! Terminal colour (D-77): what is painted and how, that it never changes the text, and what
//! turns it on and off.
//!
//! Needs the sandbox, as `snapshot.rs` does: set `XIN_SKIP_SANDBOX_TESTS=1` where that's not
//! available.

mod common;

use std::path::Path;
use std::process::Command;

use common::{project, text, xin};

/// `text` without its escapes: colours and links.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('\x1b') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let end = match rest.strip_prefix(']') {
            Some(_) => rest.find("\x1b\\").expect("a link's end") + 2,
            None => rest.find('m').expect("a colour's end") + 1,
        };
        rest = &rest[end..];
    }
    out + rest
}

/// `word` in the colour `sgr`.
fn painted(sgr: &str, word: &str) -> String {
    format!("\x1b[{sgr}m{word}\x1b[0m")
}

fn coloured(dir: &Path, args: &[&str]) -> String {
    text(&xin(dir, &[&["--color", "always"], args].concat()))
}

const GREEN: &str = "32";
const RED: &str = "1;31";
const YELLOW: &str = "1;33";
const BLUE: &str = "34";
const DIM: &str = "2";
const BOLD: &str = "1";

#[test]
fn states_have_their_colours_and_the_text_stays() {
    if std::env::var_os("XIN_SKIP_SANDBOX_TESTS").is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    project(
        dir,
        &[
            ("good", "r2", "echo > f"),
            ("bad", "r2", "exit 3"),
            ("after", "bad", "echo > f"),
        ],
    );
    // The lines of a build.
    let out = coloured(dir, &["build"]);
    for (sgr, word) in [
        (GREEN, "built"),
        (BLUE, "ingested"),
        (RED, "FAILED"),
        (YELLOW, "skipped"),
    ] {
        let want = painted(sgr, word);
        assert!(out.lines().any(|l| l.starts_with(&want)), "{word}: {out:?}");
    }
    let out = coloured(dir, &["build", "good"]);
    assert!(out.contains(&painted(DIM, "cached")), "{out:?}");

    // Views of what is there: the same text with and without colour.
    for args in [
        &["job", "show", "good"][..],
        &["job", "show", "bad"],
        &["job", "show", "base"],
        &["snapshot", "show"],
        &["job", "show", "nothing"],
    ] {
        let without = text(&xin(dir, args));
        let with = coloured(dir, args);
        assert!(!without.contains('\x1b'), "{args:?}: {without:?}");
        assert!(with.contains("\x1b["), "{args:?}: {with:?}");
        assert_eq!(plain(&with), without, "{args:?}");
    }

    // Lists that are piped have none, whatever is asked for.
    for args in [&["snapshot", "list"][..], &["failed", "list"]] {
        let with = coloured(dir, args);
        assert!(!with.is_empty() && !with.contains('\x1b'), "{with:?}");
    }

    // A job's state and how its run ended, its id, its labels.
    let good = coloured(dir, &["job", "show", "good"]);
    assert!(good.contains(&painted(GREEN, "cached")), "{good:?}");
    assert!(good.contains(&painted(GREEN, "ok")), "{good:?}");
    assert!(good.contains(&painted(BOLD, "good")), "{good:?}");
    assert!(good.starts_with(&painted(DIM, "job")), "{good:?}");
    let base = coloured(dir, &["job", "show", "base"]);
    assert!(base.contains(&painted(BLUE, "ingested")), "{base:?}");

    // A snapshot by the 8 digits it goes by.
    let args = ["snapshot", "show"];
    let whole = text(&xin(dir, &args));
    let id = whole.split("snap_").nth(1).unwrap().get(..64).unwrap();
    let want = format!("snap_{}{}", painted(BOLD, &id[..8]), painted(DIM, &id[8..]));
    let show = coloured(dir, &args);
    assert!(show.contains(&want), "{want:?} in {show:?}");

    // A result that a check doesn't get again.
    project(
        dir,
        &[("rand", "r2", "cat /proc/sys/kernel/random/uuid > f")],
    );
    coloured(dir, &["build"]);
    let out = coloured(dir, &["check"]);
    let want = painted(RED, "DIFFERS");
    assert!(out.lines().any(|l| l.starts_with(&want)), "{out:?}");

    // An error's label.
    let e = coloured(dir, &["job", "show", "nothing"]);
    assert!(e.starts_with(&painted(RED, "xin:")), "{e:?}");
}

/// `--color` decides over `NO_COLOR`, that over `CLICOLOR_FORCE`, that over there being no
/// terminal. Empty and `0` are not set.
#[test]
fn what_turns_colour_on() {
    let tmp = tempfile::tempdir().unwrap();
    for (env, args, on) in [
        (&[][..], &[][..], false),
        (&[("CLICOLOR_FORCE", "1")], &[], true),
        (&[("CLICOLOR_FORCE", "0")], &[], false),
        (&[("CLICOLOR_FORCE", "")], &[], false),
        (&[("CLICOLOR_FORCE", "1"), ("NO_COLOR", "1")], &[], false),
        (&[("CLICOLOR_FORCE", "1"), ("NO_COLOR", "")], &[], true),
        (&[("NO_COLOR", "1")], &["--color", "always"], true),
        (&[("CLICOLOR_FORCE", "1")], &["--color", "never"], false),
    ] {
        let o = Command::new(common::XIN)
            .args(args)
            .args(["snapshot", "list"])
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR_FORCE")
            .envs(env.iter().copied())
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let e = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(plain(&e).starts_with("xin:"), "{e:?}");
        assert_eq!(e.contains('\x1b'), on, "{env:?} {args:?}: {e:?}");
    }
}
