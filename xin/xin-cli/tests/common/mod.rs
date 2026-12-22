//! A small project of build jobs on a busybox base, and running `xin` in it.
#![allow(dead_code)]

use std::path::Path;
use std::process::{Command, Output};

use fs_err as fs;

pub const XIN: &str = env!("CARGO_BIN_EXE_xin");

pub fn xin(dir: &Path, args: &[&str]) -> Output {
    Command::new(XIN)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

pub fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

/// A project of build jobs `(id, input, script)` on a busybox base (`sh cat seq echo head
/// sleep`), with inputs `r1`, `r2`.
pub fn project(dir: &Path, jobs: &[(&str, &str, &str)]) {
    let bin = dir.join("base/bin");
    if !bin.exists() {
        fs::create_dir_all(&bin).unwrap();
        fs::copy(
            std::env::var_os("XIN_BOOTSTRAP").expect("XIN_BOOTSTRAP"),
            bin.join("busybox"),
        )
        .unwrap();
        for a in ["sh", "cat", "seq", "echo", "head", "sleep"] {
            fs_err::os::unix::fs::symlink("busybox", bin.join(a)).unwrap();
        }
    }
    let mut nodes = vec![r#""base": {"kind": "ingest", "drv": {"path": "base"}}"#.to_owned()];
    for (n, t) in [("r1", "one"), ("r2", "two")] {
        fs::write(dir.join(n), t).unwrap();
        nodes.push(format!(
            r#""{n}": {{"kind": "ingest", "drv": {{"path": "{n}"}}}}"#
        ));
    }
    for (id, input, script) in jobs {
        nodes.push(format!(r#""{id}": {{"kind": "build", "drv": {{"base": "base", "inputs": {{"r": "{input}"}}, "script": "{script}"}}}}"#));
    }
    fs::write(
        dir.join("xin.json"),
        format!("{{\"xin\": 1, \"nodes\": {{{}}}}}", nodes.join(",\n")),
    )
    .unwrap();
}

/// An inline snapshot with what varies between runs (temp dirs, hashes, times) redacted.
#[allow(unused_macros)]
macro_rules! snap {
    ($value:expr, @$expected:literal) => {
        insta::with_settings!({filters => vec![
            (r"[/\w.-]*/\.tmp\w+", "[tmp]"),
            (r"\b(oh|ih|snap|log)_[0-9a-f]{12,64}", "${1}_[hash]"),
            (r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d", "[time]"),
        ]}, {
            insta::assert_snapshot!($value, @$expected);
        })
    };
}
