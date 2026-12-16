# Refactoring plan: DRY, maintainable, built on the ecosystem (D-118)

Goal: a smaller, easier to maintain codebase with **the same features and the same
behaviour**. Fewer lines are a consequence, not the target: we remove duplication and hand-written
code that a well-maintained crate does as well or better.

Baseline (December 2026): Rust source ≈30.7k lines in six crates (store 8.0k, cli 7.5k,
sandbox 5.8k, graph 5.6k, py 2.1k, remote 1.6k); integration tests ≈7.2k, inline tests ≈1.7k;
Python ≈4.6k (`_core.py` 2.3k); ≈90 `unsafe` blocks, mostly raw `libc`.

## Ground rules

- **No feature is removed and no behaviour changes.** Output text may change only where a test
  shows it was unintended, and then in a commit of its own.
- **The store format stays byte-identical:** `xin-store/tests/vectors/` passes unchanged after
  every step; `python3 tools/xin_ref.py xin/xin-store/tests/vectors` too.
- One commit per step (per swapped crate, per merged helper), each with `cargo nextest run` and
  `cargo clippy --all-targets` clean, so any step can be reverted on its own.
- The CLAUDE.md rules stay: `fs-err` for file access, `jiff` for time, `thiserror` per module,
  `Value::pretty()` for non-hashed JSON, colour only in `style.rs`. A syscall wrapper that
  replaces raw `libc` still names its path in its error.
- After CLI or `xin` package changes: `python3 docs/gen_reference.py target_claude/debug/xin`.

## Phase 0: measure (half a day)

- `cargo llvm-cov nextest`: code no test runs is either dead or untested; both are findings.
- `cargo machete`; `pub` items used only inside their crate.
- Count lines and `unsafe` per crate before and after each phase.

## Phase 1a: local swaps for crates (low risk, each one commit)

| Hand-written now | Replacement |
|---|---|
| Raw `libc`: `flock` (`store.rs`), `renameat2` (`results.rs`), termios, signal masks, `sched_setaffinity`, `prctl`, `poll`, `waitpid`, `dup2`, `sendmsg` with fds | `rustix` |
| inotify in `xin-cli/src/watch.rs` | `inotify` (Linux only, thin) |
| Signal handling in `xin-cli/src/interrupt.rs` (the first Ctrl-C stops cleanly, a second kills: stays ours) | `signal-hook` |
| Colour detection and styling in `xin-cli/src/style.rs` (`NO_COLOR`, `CLICOLOR_FORCE`, `--color`); D-77 and D-81 stay | `anstyle` + `anstream` (already pulled in by clap); `supports-hyperlinks` for D-81 |
| `/dev/urandom` read in four places (`store.rs`, `exec.rs`, `check.rs`, `sign.rs`) | `getrandom` (already in the tree) |
| `parse_duration` twice (`main.rs`, `format.rs`) | `jiff`'s friendly duration format; first pin down which forms the graph format accepts |
| `human()` (`main.rs`), `parse_size` (`format.rs`) | `bytesize`; same check of accepted units |
| `unix_now`, `random_hex` defined in both `xin-store` and `xin-sandbox` | one copy in `xin-store` |

## Phase 1b: serde for records and the graph format

- `xin-graph/src/format.rs` (1.65k lines) validates every field by hand (`Fields`), and about ten
  hand-written `to_value`/`from_value` pairs live in store, sandbox and remote (`Layout`,
  `NixImport`, `NixArchive`, `LookupAnswer`, `Signature`, exec records, attachments, …).
- Replace them with `#[derive(Serialize, Deserialize)]`, `deny_unknown_fields`, and
  `serde_path_to_error` for messages that name the field (`a.drv: unknown field "inptus"`).
- Hashed records still go through `xin_store::Value` and the canonical encoding (D-24): a serde
  serializer into `Value`, so hashing does not depend on serde_json's output. The golden vectors
  prove it.
- Try `serde_json_canonicalizer` for `canon.rs` (D-24 is RFC 8785 restricted to integers);
  keep the float rejection ours. Adopt only if the vectors are byte-identical.
- Error-message tests that check exact wording get updated deliberately, in the same commit.
- **Status (done for xin-store, xin-sandbox, xin-remote and the graph parser):** every
  converted writer was checked byte for byte against the old one before the old one was deleted;
  the golden vectors are unchanged. The line count did not fall (Rust sources +≈450, mostly
  the record types and `codec.rs`): the gain is that each record's fields, optionality and
  byte handling are declared once, and readers no longer take records apart by hand. Left for
  later: the callers in `xin-graph` (`snapshot.rs`, `eval.rs`), `xin-cli` and `xin-py` that still
  read snapshots and execution records field by field; required graph fields as plain (not
  `Option`) types, so serde reports them missing.

## Phase 1c: graphs

- **Job graph (in memory): `petgraph`.** `DiGraphMap<&str, ()>`, built in `BTreeMap` order so
  results stay deterministic. `algo::toposort` replaces `topo_order` (`format.rs:1314`); on a
  cycle, `kosaraju_scc` recovers the full path for the message (`a -> b -> a`). `Sched`'s
  hand-kept `waiting` counts and `dependents` lists (`eval.rs`) become edges in both
  directions (`neighbors_directed`), and the longest-remaining-path priority is one reverse
  pass over the topological order. Ties are broken by job id where output depends on order.
- **Store objects (lazy, fallible): one helper in `xin-store`,** not petgraph, because the edges
  are read from disk on demand and every read can fail:
  ```rust
  fn reach<N: Ord + Clone, E>(roots, succ: impl FnMut(&N) -> Result<impl IntoIterator<Item = N>, E>) -> Result<BTreeSet<N>, E>
  fn post_order<N: Ord + Clone, E>(roots, succ: …) -> Result<Vec<N>, E> // dependencies first
  ```
  Each written with its own stack rather than recursion, so deep reference chains can't
  overflow the stack. Replaces `Store::closure` (`store.rs:1318`), the visits in `prune.rs:290`,
  `push.rs:229`, `nix_archive.rs:325`, `gc.rs` `nix_closure_lenient`, and `elf.rs` `closure`.

- **Status (done):** `Graph::needs` (a petgraph `DiGraphMap`, built once per run) serves
  `topo_order`, the scheduler's dependents, `critical_paths`, `wanted` and `xin check`'s
  `upstream_of`; same orders as before (checked on 300 random graphs). `xin_store::walk::{reach,
  post_order}` replaced the store-object walks in store, prune, push, nix_archive, gc and elf.
  The scheduler's waiting counters stay: they are run state, not graph structure.

## Phase 1d: split `eval.rs`

- `evaluate_versions` is one function of about 640 lines; reproducibility checks (D-93) are
  threaded through the scheduler (`Check`, `CheckJob`, `check_lookup`, `check_fetch`,
  `checked_cold`, `check_priorities`), and remote transfers (`Transfers`) likewise.
- Pull out a scheduling core on top of the petgraph job graph; checks and transfers become
  hooks around it. Same behaviour, smaller functions, each part testable on its own.
- **Status (done):** `eval.rs` is the module `eval/`. `mod.rs` keeps the public API unchanged;
  `engine.rs` is the loop, an `Engine` whose turn is a dozen named steps (queue leaves, spawn
  fetches, look up a wave, admit, report, take messages), none longer than ≈80 lines;
  `deps.rs` (`Sched`) and `run.rs` (one version, `supersede`) are the scheduling core;
  `build.rs`, `leaf.rs`, `lookup.rs`, `estimates.rs` do a node's work. Checks (D-93) are the
  hooks in `check.rs` (`priorities`, `demote`, `cpus`, `cold`, `lookup`, `expired`, `result`,
  `fetch`), downloads and ephemeral remakes (D-50, D-115) are `Transfers`' methods: the engine
  no longer reaches into either. New unit tests for `Sched` and `Transfers`. Lines rose
  (2990 → 3650, ≈250 of them new tests; the rest module headers and the engine's state as
  struct fields): as in 1b, the gain is structure, not size.

## Phase 1e: one engine for removal

- Five overlapping mechanisms: `xin-store` `gc.rs` (805), `prune.rs` (506),
  `history_prune.rs` (405); `xin-cli` `prune.rs`, `forget.rs`; plus the retention rules (D-113,
  D-114, D-116).
- One model: compute the roots to keep, sweep the rest. gc, `store prune`, `forget` and
  pruned clones (D-100) become different root sets (and actions) over the same traversal
  helpers from Phase 1c. Every existing command and flag stays.
- **Status (done):** `xin-store/src/keep.rs` is the model: which snapshots stay (`window` with a
  `Policy`: the retention rules, prune's `--before` and views), what a snapshot roots (`Roots`,
  `snapshot_objects`), one closure over objects, Nix paths and copied imports (`Sources::close`:
  lenient over one store for gc, strict over several for a pruned clone), the pins jobs used
  (`PinsUsed`, D-100 and D-113: pruned clones and `pins_to_prune` share it), and the listing of
  sharded directories. gc, `store prune`, `forget` and pruned clones keep their own actions
  (delete objects, sweep history and pins, trash, copy) over those. `forget`'s fixed point is
  `walk::reach`. Checked against the old code: with both in one binary, every gc, history prune,
  pruned-clone plan and forget of the test suite (27, 11, 7, 7) gave the same report. Lines:
  about the same (+130 with the new tests); the duplicated rules are gone.

## Phase 1f: CLI structure

- `xin-cli/src/main.rs` (2.6k lines; `run` and `build` about 400 lines each): one module per
  subcommand group; one shared "open the store, find the project, open the lock file" context
  instead of the repeated preamble.
- **Status (done):** `main.rs` (3480 → 220 lines) is `Cli`, `Cmd` and a dispatch of one line
  per command. Each group is a module with its clap types and handlers: `build.rs` (`build`,
  `watch`, `eval`, `init`), `program.rs` (the graph program and `load`), `job.rs`, `check.rs`,
  `snapshot.rs`, `lock.rs`, `nix.rs`, `failed.rs`, `remote.rs` (`serve`, `key`, `push`), and
  `store/` (`mod.rs` and the small commands; `gc.rs`, `prune.rs`, `pruned_clone.rs`,
  `forget.rs`, `locations.rs`, `nix.rs`). `context.rs` is the shared start: `Ctx` (`--store`,
  `open`, `root`, `lock`, `project`, and `project_store` for build and watch, which creates
  it), `Project` (root, graph, `open_stores`, `refresh_roots`). Argument structs replace the
  copies of clap fields (`GcArgs`, `PruneArgs`; `check::run` takes `CheckArgs`).
  `build` is a dozen steps: the version callbacks are methods of `Progress` (`settled`,
  `started`, `done`, `line`, `interrupted`), no longer ~450 lines of closures. The generated
  CLI reference is unchanged, so every command, flag and help text is. Lines: +320 (module
  headers and imports); the gain is structure.

## Phase 1g: Nix in one place

- `xin-store/src/nix.rs`, `xin-sandbox/src/nix.rs`, `xin-sandbox/src/nix_archive.rs`, and `Flake`
  / `Packages` in `_core.py`: one module with one clear boundary (store paths and import records
  in `xin-store`, everything that runs `nix` in `xin-sandbox`).
- **Status (done):** `xin-store/src/nix.rs` is all of Nix in the store: `NixPath`, the records,
  and the `Store` methods that were spread over `store.rs` and `shared.rs` (records of `n/`,
  copies, `roots/nix/`), with one reader and writer for both record kinds and the root links
  behind `nix_roots_dir`, `has_nix_root`, `remove_nix_root` (no more `roots/nix` paths built
  in other crates). `xin-sandbox/src/nix/` is everything that runs Nix: `mod.rs` (specs, lock
  keys and pins, resolve, import, roots), `run.rs` (the commands, their errors, reading their
  output), `archive.rs` (D-106; was `nix_archive.rs`). Both spec kinds have one
  `command`/`build` pair, used by resolve and archive alike, where each assembled the same Nix
  calls. Python: `Flake`, `Packages`, `nix_value`, `render_nix` and the version of a nix node
  are `xin/_nix.py`. No behaviour change: the generated references are unchanged. Lines: about
  the same (Rust +28, Python +33: module headers and imports).

## Phase 1h: Python `xin` package

- `State` (364 lines), `Builder` and `Packages` in `_core.py` restate the node kinds that
  `format.rs` defines. Share the field tables: generate the Python side from the Rust
  definitions (or a common schema) so a new field is added once.
- **Status (done):** the field tables had three copies: the graph format's structs
  (`format.rs`), the lists in `xin-py/src/check.rs`, and `DRV`, `NET_DRV`, `RESOURCES`, `META`,
  `KIND_FIELDS` in `_core.py`; and the typed keyword arguments five: `Fields` (which had
  drifted: no `ephemeral`, no `oh`), `xin.build`, `xin.netbuild`, `Builder.build`,
  `Builder.netbuild`. Now `xin_graph::format::kind_fields` reads each kind's fields from the
  structs' `Deserialize` (the struct is the one place a field is added); the program's tables
  (`_xin.node_fields()`) take them from there. In Python each field's type is written once, in `BuildFields` / `NetbuildFields` (and `Fields`, both for `set`), and the four
  signatures are `**fields: Unpack[…]`, written out as keyword parameters by the stubs and the
  reference as before; `check_kwargs` gives Python's error for a misspelled one. The test
  `job_fields_match_the_graph_format` fails when a field is added to one side only. Output: the
  graph parser's "expected one of" lists the fields in the order the program's checks always did
  (its own commit); the reference shows `export` first, `outputs` and `oh` last, and `set` with
  its fields; `set(base=xin.CALLER)` is a clear error instead of a failure when the graph is
  written. A field is now added in the struct and in one TypedDict (plus its meaning and docs).
- Then `xin-py/src/check.rs` (a second set of rules for one node, with its own messages) went:
  the program's check of a node as it is declared is `xin_graph::format::check_node`, the
  parser's own `parse_node` without what needs the rest of the graph (dangling references,
  store names, a base still to come from `under(base=)`). One set of rules, and the program now
  catches at the call what only the parser caught before (bad outputs, resources, literals,
  fetches, forks). Its messages are the parser's, the place without the node id:
  `a: drv.inputs.x: invalid label "bad/label" ([A-Za-z0-9._-]+)`.

## Phase 1i: terminal UI and low-level crates (each tried, kept only if smaller and equal)

| Hand-written now | Candidate | Caveat |
|---|---|---|
| LATER; Raw key mode (`keys.rs`), escape codes and window size in `statusbar.rs` | `crossterm`; perhaps `indicatif` for the bottom status line | Our redraw rules (D-107) are specific; try first |
| DONT: ELF parsing (`xin-py/src/elf.rs`) | `goblin` or `object` | Resolving through RUNPATH stays ours |
| DONE: seccomp filter and user notification (`trace.rs`, 17 `unsafe`) | `libseccomp` | Needs the C library (from Nix); `seccompiler` lacks user notification |
| DONE: Job-id globs (`xin-graph/src/glob.rs`) | `globset` with `literal_separator(true)` | Check `**` edge cases against the existing tests - ommit that edge case, doesn't matter |

## Phase 1j: tests

- One shared fixture crate for the integration tests (`xin-cli/tests/common` and its siblings).
- Table-driven parser tests (`format.rs` has ≈290 lines of inline tests).
- `insta` snapshots and `assert_cmd` for CLI output.
- Remove tests that check the same behaviour at both the unit and integration level.

## Kept hand-written, on purpose

- Hashing, sealing, the content stream (`tree.rs`, `seal.rs`, `archive.rs`): the store format.
- cgroup v2 (`cgroup.rs`): `cgroups-rs` is large and built around v1; delegation under v2 is a
  few file writes.
- bubblewrap arguments, the deadlock watchdog (D-82), fetching through curl, git and tar (D-29).

## Order

0 → 1a → 1b → 1c → 1d → 1e → 1f → 1g → 1h → 1i → 1j. Phase 1a first: local, covered by the
existing tests, and it removes most `unsafe`. 1c before 1d, so the eval split starts from a
smaller `Sched`; 1d before 1e, so removal reuses the traversal helpers.

## Optional: the design document

`docs/design.md` (3.7k lines): decisions that only renamed commands and were later superseded
(e.g. D-73, D-104) can shrink to one-line pointers. No decision is renumbered.
