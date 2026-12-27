# Copies of dependencies

Used in place of the published crates (`[patch.crates-io]` in `../Cargo.toml`), for fixes that
aren't released. They aren't workspace members: `cargo fmt`, clippy and the tests leave them alone.

- **`tiny_http`**: version 0.12.0 from crates.io (`src/`, `Cargo.toml` and the licenses), its
  warnings turned off in `Cargo.toml`.
