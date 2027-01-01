# xin

A scientific build & workflow system (Nix-inspired, output-content-addressed,
multi-store, iterative). The design lives in `docs/design.md`: decisions are numbered
D-n, open questions Q-n. Record new decisions there and refer to them by number in code.

Cargo workspace in `xin/`: `xin-store` (format, hashing, on-disk store),
`xin-sandbox` (bubblewrap + cgroups + the executors for `build` jobs, `nix` and `fetch` nodes),
`xin-graph` (the JSON graph format and its evaluation, D-36; workers, D-211), `xin-remote` (the xin server
and its client, D-48), `xin-py` (the graph program `xinfile.py`: embedded Python 3.14 and the
`xin` package, D-59, D-74), `xin-cli` (the `xin` binary).
`xin/vendor/` is for copies of dependencies with fixes that aren't released, none at present (its README; D-191).
Building `xin-py` needs `PYO3_PYTHON` pointing at a Python 3.14 (the dev shell sets it).
Overviews: `docs/content/reference/store-layout.md`, `docs/content/reference/graph-format.md`.
User docs: `docs/content/` (a Hugo site, `hugo` in `docs/`), organised by Diátaxis: tutorials,
how-to, reference, explanation. After changing the CLI or the `xin` package, regenerate the
generated reference (`cli.md`, `python-api/`): `python3 docs/gen_reference.py` (it builds `xin` first; a new public
name needs a place in its `PAGES`, and it fails on undocumented parameters).
`examples/` has small projects for manual testing (each with a README).
Text for users never cites the design doc (no D-n, Q-n or `§`): `docs/content/`, `examples/`
(comments too), and what the generated pages are made from, public docstrings and CLI help
(clap `///` comments). Say what holds; the number goes in a `//` or `#` comment beside it.
The one exception: `docs/content/explanation/_index.md` points to `docs/design.md`.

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
- **Errors are `error_stack` reports** (`xin_store::report`): one `thiserror` enum per
  crate/module, and functions return `Result<T, Report<ThatEnum>>`, so every error records
  where it began (and a backtrace) and each module it passes through.
  - Wrapping variants hold a `Passed<Inner>` (`Io(#[from] Passed<io::Error>)`,
    `#[error(transparent)]`): the message of the error below, which stays in the report.
  - Pass an error on with `.pass()?` (a plain error or another module's report); a variant
    of your own with `Err(MyError::X(..))?` or `Report::new(..)`. `passed(e)` for an error
    at hand, `passed_as::<Inner, _, _>(report)` to pass a report on as the variant for
    `Inner`. Keep the report when replacing a message: `e.change_context(..)`, not a new
    error from `e.to_string()`.
  - Match on variants with `e.current_context()` or `result.as_context()`; find an error
    anywhere below with `e.downcast_ref::<T>()`, an I/O error's kind with `io_kind(&e)`.
  - Pure value errors (`CanonError`, `IdError`, `FormatError`, `Glob::new`'s `String`) stay
    plain; `.pass()` starts their report at the caller.
  - `xin-cli`: `Res<T>` is `Result<T, Report<CliError>>`; `err!(…)` makes one,
    `.context(…)`/`.with_context(…)` on `Option`s, `.wrap(|e| format!(…))` to say more
    about an error while keeping it. `RUST_BACKTRACE=1` (or `RUST_LIB_BACKTRACE=1`) shows
    each error's trace: every layer's `file:line` and the backtrace where it began.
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
- **Rust code is formatted with `cargo fmt`** (in `xin/`, default rustfmt settings): run it
  after every change to a `.rs` file, including conflict resolutions and mechanical edits.
- **Before finishing**: `cargo fmt`, then `cargo nextest run` and `cargo clippy --all-targets`
  in `xin/`, with zero warnings. nextest runs all crates' tests in one pool (about 3x faster than
  `cargo test`, which runs one test binary after another) and kills a test that hangs
  (`xin/.config/nextest.toml`). `cargo test` still works. There are no doc-tests (nextest
  skips them): if you add some, run `cargo test --doc` too.
- **Coverage:** `tools/coverage.sh` (cargo-testmap, about a minute) says which tests cover each line:
  `testmap/report/index.html` in the target directory. `// cov:excl-line`,
  `// cov:excl-start` … `// cov:excl-stop` for what can't be tested, sparingly.
- **Mutation testing:** `tools/mutants.sh` (cargo-mutants) says which changes to the code no test
  notices: `xin/target/mutants/mutants.out/missed_filtered.txt`. All 8000 mutants take many hours:
  give it files (`-f xin-store/src/gc.rs`), a `--shard 1/50`, or a diff:
  `git diff --relative=xin main > xin/target/d; tools/mutants.sh --in-diff target/d` (not in `/tmp`,
  which it replaces). `// mutants::skip` on the line of a mutant that changes nothing that matters.
  Always through the script: it confines the mutants, which are broken versions of code that
  deletes files.
  For the `xin` package's Python: `tools/mutants_py.sh` (all of it: about 2 hours; or `_nix.py`,
  `--limit 50`, `--again` for what the last run missed), results in `xin/target/mutants-py/missed.txt`.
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
- just commit using jj, ignore missing author warnings, do not warn me about that.
