# xin

A scientific build & workflow system (Nix-inspired, output-content-addressed,
multi-store, iterative). The design lives in `docs/design.md`: decisions are numbered
D-n, open questions Q-n. Record new decisions there and refer to them by number in code.

Cargo workspace in `xin/`: `xin-store` (format, hashing, on-disk store),
`xin-sandbox` (bubblewrap + cgroups + the executors for `build` jobs, `nix` and `fetch` nodes),
`xin-graph` (the JSON graph format and its evaluation, D-36), `xin-remote` (the xin server
and its client, D-48), `xin-py` (the graph program `xinfile.py`: embedded Python 3.14 and the
`xin` package, D-59, D-74), `xin-cli` (the `xin` binary).
Building `xin-py` needs `PYO3_PYTHON` pointing at a Python 3.14 (the dev shell sets it).
Overviews: `docs/content/reference/store-layout.md`, `docs/content/reference/graph-format.md`.
User docs: `docs/content/` (a Hugo site, `hugo` in `docs/`), organised by Diátaxis: tutorials,
how-to, reference, explanation. After changing the CLI or the `xin` package, regenerate the two
generated reference pages: `python3 docs/gen_reference.py target_claude/debug/xin`.
`examples/` has small projects for manual testing (each with a README).

## Ground rules for the crates

- **Network file shares (NFS, SMB) are out of scope (D-56).** Stores and projects live on
  local disk; don't add fallbacks or workarounds for network filesystems.

- **Command lines are parsed with `clap` (derive API).** No hand-written argument
  parsing.
- **Filesystem access goes through `fs-err`**: `use fs_err as fs;` in src *and* tests,
  including `fs_err::os::unix::fs::{symlink, OpenOptionsExt}`, so every I/O error names
  the path and operation. Don't wrap I/O errors just to add a path; `fs-err` already does.
  Types like `std::fs::Permissions` and `Metadata` still come from `std::fs`.
  - `fs-err` preserves `io::ErrorKind` but not `raw_os_error()`: match on
    `e.kind()` (`AlreadyExists`, `DirectoryNotEmpty`, `NotFound`, …).
  - Raw syscalls via `libc` (utimensat, syncfs, …) must put the path into their error
    message themselves.
- **Dates and wall-clock time go through `jiff`, exclusively.** `jiff::Timestamp::now()`
  for "now" (`.as_millisecond()` / `.as_second()` for stored Unix times),
  `Timestamp::from_millisecond` + `strftime` for display, `TimeZone::system()` for local
  calendar days, `SignedDuration` for day/hour arithmetic on timestamps. No hand-rolled
  calendar math, no `SystemTime::now().duration_since(UNIX_EPOCH)`, no `libc::localtime_r`,
  no `chrono`/`time`. `std::time::{Instant, Duration}` stay for timeouts and elapsed time,
  and `SystemTime` only where a std API demands it (`set_modified`, `Metadata::modified`:
  convert with `Timestamp::try_from`).
- **Errors**: one `thiserror` enum per crate/module. `#[error(transparent)]` for I/O,
  with context variants only where they add meaning beyond the path. The exception is
  `xin-cli`, which uses `anyhow` (`Res<T>` = `anyhow::Result<T>`; `anyhow!(…)`,
  `.context(…)`/`.with_context(…)` on `Option`s), so that `RUST_BACKTRACE=1` prints where
  an error entered the CLI.
- **The store format is frozen by `xin-store/tests/vectors/`.** Any change to
  `expected.json` is a format change: discuss it, then regenerate with
  `XIN_REGEN_VECTORS=1 cargo test --test golden` and re-check with
  `python3 tools/xin_ref.py xin/xin-store/tests/vectors` (needs Python `blake3`).
- **Hashed records** are built with `xin_store::Value` and encoded canonically (D-24).
  No floats in hashed records.
- **All other JSON xin writes or prints goes through `Value::pretty()`** (D-40): records,
  `xin.lock`, files for jobs, CLI output. Only files whose name is the hash of their bytes
  (`d/` recipes, `s/` snapshots) use `Value::encode()`. Read pretty files with
  `decode_lenient`. No `serde_json::to_string*` and no hand-built JSON.
- **Terminal colour goes through `xin-cli/src/style.rs`** (D-77): no escape codes elsewhere,
  and the text is the same with and without colour (tests see it without).
- **Before finishing**: `cargo nextest run` and `cargo clippy --all-targets` in `xin/`, with
  zero warnings. nextest runs all crates' tests in one pool (about 3x faster than
  `cargo test`, which runs one test binary after another) and kills a test that hangs
  (`xin/.config/nextest.toml`). `cargo test` still works. There are no doc-tests (nextest
  skips them): if you add some, run `cargo test --doc` too.
- **Sandbox tests** (`xin-sandbox/tests/build.rs`, `xin-graph/tests/graph.rs`) need bubblewrap, a systemd user
  session with cgroup delegation and `XIN_BOOTSTRAP` (a static busybox; set by the dev
  shell). Each test re-executes itself in a delegated scope via `scoped()`. Set
  `XIN_SKIP_SANDBOX_TESTS=1` where that's unavailable. The Nix tests also need a Nix
  daemon (they skip themselves otherwise, or with `XIN_SKIP_NIX_TESTS=1`);
  `nix_from_nixpkgs` is `#[ignore]`d (network, nixpkgs eval): run it with
  `cargo test --test build nix_from_nixpkgs -- --ignored`.
- Fetch tests (`xin-sandbox/tests/fetch.rs`) are offline (`file://` URLs, local git repos) but
  need `curl`, `git` and `tar` on the host!
- Store objects are read-only by design (D-26): remove stores with `xin store rm`, or
  `chmod -R u+w` first.
