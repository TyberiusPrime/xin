//! Shared by the test files: inline snapshots with what varies between runs redacted.
#![allow(unused_macros)]

macro_rules! snap {
    ($value:expr, @$expected:literal) => {
        insta::with_settings!({filters => vec![
            (r"[/\w.-]*/\.tmp\w+", "[tmp]"),
            (r"\b(oh|ih|snap|log)_[0-9a-f]{12,64}", "${1}_[hash]"),
            (r"sha256-[A-Za-z0-9+/]{43}=", "sha256-[hash]"),
            (r"127\.0\.0\.1:\d+", "127.0.0.1:[port]"),
            (r"marked down for \d+s", "marked down for [n]s"),
        ]}, {
            insta::assert_snapshot!($value, @$expected);
        })
    };
}
