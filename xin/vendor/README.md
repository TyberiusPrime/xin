# Copies of dependencies

Used in place of the published crates (`[patch.crates-io]` in `../Cargo.toml`), for fixes that
aren't released. They aren't workspace members: `cargo fmt`, clippy and the tests leave them alone.

- **`tiny_http`**: version 0.12.0 from crates.io (`src/`, `Cargo.toml` and the licenses), its
  warnings turned off in `Cargo.toml`.
  Fixed: of connections that arrive together, some waited without a thread until another
  connection closed (`src/util/task_pool.rs`; the change of
  <https://github.com/tiny-http/tiny-http/pull/291>). Back to the published crate once a release
  has it; `connections_that_arrive_together_are_all_answered` in `xin-remote/tests/server.rs`
  tells.
