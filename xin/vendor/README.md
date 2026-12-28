# Copies of dependencies

Used in place of the published crates (`[patch.crates-io]` in `../Cargo.toml`), for fixes that
aren't released. They aren't workspace members: `cargo fmt`, clippy and the tests leave them alone.

None at present. `tiny_http` was one, until its 0.12.1 had the fix
(<https://github.com/tiny-http/tiny-http/pull/291>).
