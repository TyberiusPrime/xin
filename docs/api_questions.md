# Python API and UX: questions and answers

A running log of questions raised while shaping the Python API (`xin` module) and the
CLI UX, each with the answer we settled on. It is raw material for the user docs, not
the docs themselves. Decisions that change the design also get a D-n in `design.md`;
the entry links to it.

Format per entry:

- **Q:** the question, as asked.
- **A:** the answer we settled on (or *open* while undecided), with a short example
  where one helps.
- **Refs:** D-n / Q-n, files, commits.

---

<!-- entries go below, newest last -->

## When a job fails, where are its stdout and stderr?

- **Q:** When a job fails, where are its stdout/stderr?
- **A (current behaviour):** Captured, never streamed. The sandbox writes them to two files,
  which become content-addressed logs in the store (`l/<sh>/<hex>`), failed runs included.
  The execution record in `x/` points to them, and the snapshot records the failed job
  together with its IH.
  - `xin build` prints a `FAILED <job>` block: the error, how long it ran, where the program
    declared the job, the end of its stderr and the command for all of it, the size of its
    stdout and the command for it, then `outputs: .xin/store/failed/<ih-prefix>/<attempt>/`
    (D-79: the kept attempt, a real path; `xin job enter` takes it too), `script: "xin job
    show '<job>'"` and `inspect: "xin job enter '<job>'"`, each on its own line.
  - `xin job log <job>` lists the runs on stderr and prints the latest run's stdout, then its
    stderr, each under a header (see "no stdout in `xin job log env`" below). `--stdout` or
    `--stderr` prints just one, `--all` prints every run, `--list` only lists them.
    The argument may also be `<job>:<output>`, an OH or IH prefix, or a path in the result view.
  - The failed run's *outputs* (not the logs) are kept, writable, at
    `<store>/failed/<ih-prefix>/<ts>-<rand>/<output>`, with `stdout.log` and `stderr.log` beside them (D-79). `xin job enter` reopens the sandbox on them.
  - The `FAILED` block itself shows the end of the run's stderr (up to 10 lines, under
    `stderr: all 3 line(s)` or `stderr: last 10 of 240 lines; all: "xin job log '<job>'
    --stderr"`), so the common case needs no second command.
- **Refs:** D-34 (failed builds), D-38 (snapshots record failed jobs), §7.2 Logs,
  §7.5 / `xin job log`; `xin-sandbox/src/exec.rs` (capture), `xin-cli/src/build.rs` (FAILED line).

## Naming a file inside a tool's output (`perl = tools.path("bin/perl")`)

- **Q:** With a nix node giving me, say, perl from nixpkgs, I have to write
  `t"{perl}/bin/perl"` in my scripts. I know I could put it on the PATH and just say `perl`,
  but is there something like `perl = tools.nixpkgs('perl').path('bin/perl')`, so I can write
  `t"{perl} -pe s~something~else~g"`?
- **A:** Yes: `.path(sub)` on a node or an output (`node.out("dev").path("include")`). It returns a
  `SubPath`, which in a t-string script becomes `$in_<name>/<sub>`.
  ```python
  perl = xin.nix("tools/perl", flake=NIXPKGS, attr="perl^out").path("bin/perl")
  xin.build("fix", script=t"{perl} -pe s~hi~ho~g < {raw} > fixed.txt")
  # script: $in_perl/bin/perl -pe s~hi~ho~g < $in_raw > fixed.txt
  ```
  - The job's input is still the **whole output**; the sub path is only text in the script.
    The IH changes with the script text, as for any other edit.
  - Works for every kind of node (nix, build, fetch, ingest), not only for tools.
  - `sub` must be relative, without `.`, `..` or `//`, and use only `A-Za-z0-9._+@%=,:-/`,
    because it goes into the script unquoted. A trailing `/` is kept: `t"{d}perl"` with
    `d = tools.path("bin/")` gives `…/bin/perl`.
  - Only usable in scripts. In `inputs=` it is an error ("as an input, pass Node(…)"), and
    `f"…"` / `str()` are errors, as for nodes. Decided to keep it that strict: a sub path in
    `inputs=` (`$in_x` pointing into a tree) isn't needed.
  - It doesn't check that the file exists; a typo shows up when the job runs.
- **Side note:** a nixpkgs attribute with several outputs (perl has `out` and `man`) has to pick
  one: `attr="perl^out"`. Otherwise the nix node fails and lists the outputs (next entry).
- **Refs:** D-59 (Python graph spike); `xin/xin-py/py/xin/_core.py` (`SubPath`,
  `render`); error cases `examples/errors/path-as-input`, `path-escapes`.

## A nix node that selects several outputs: which ones are there?

- **Q:** Without picking perl's output, the error says `selects 2 store paths; pick one output
  (e.g. attr: "pkg^bin"): /nix/store/…-perl-5.40.0-man /nix/store/…-perl-5.40.0`. It doesn't
  list the actual output names, and perl has no `^bin`.
- **A:** Fixed. The error now names each output and gives a selector you can copy, using
  `out` if it is one of them:
  ```
  FAILED    tools/perl: selects 2 outputs of perl-5.40.0; pick one with `attr: "perl^out"`:
    man      /nix/store/6c4m…-perl-5.40.0-man
    out      /nix/store/j1sc…-perl-5.40.0
  ```
  For `expr=` nodes the hint is `pick one in the expression, e.g. (…).out`.
  - The pin in `xin.lock` stores only paths, so the names come from Nix's naming rule:
    `out` is `<name>`, any other output is `<name>-<output>`.
  - A nix node gives exactly one store path, i.e. one output. To use several outputs of one
    package (`dev` and `lib`), declare one node each (`attr="zlib^dev"`, `attr="zlib^out"`).
- **Refs:** D-35 (`nix` nodes); `xin-graph/src/eval/leaf.rs` (`several_outputs`),
  `xin-store/src/nix.rs` (`NixPath::name`).

## `xin job log tools/base` says "tools/base was resolved in its latest snapshot": what does that mean?

- **Q:** `xin job log tools/base` → `xin: tools/base was resolved in its latest snapshot`. What is it
  trying to tell me?
- **A:** That `tools/base` is a **nix node**. "Resolved" is its state: Nix provided a store path,
  and xin ran nothing for it, so xin has no log. The old message just printed the state word.
  It now says so and shows Nix's build log itself (what `nix log <path>` prints):
  ```
  tools/perl is a nix node: Nix provided /nix/store/…-perl-5.40.0; its build log, from https://cache.nixos.org:
  …the log…
  ```
  The header goes to stderr (left out with `--stdout`/`--stderr`), the log to stdout. "from
  daemon" means it was built on this machine. Without a log anywhere, it's an error saying so.
  - It asks Nix exactly as the user would, so binary caches are included: that can mean a
    network request (about 0.3 s).
  - **Ingest nodes** show where the content came from and when (follow-up question: "can we
    tell the user what was ingested, from where, at what time?"):
    ```
    raw/a is an ingest node: xin copied it in, nothing ran, so there is no log.
      content   oh_858c3b98fcc0
      from      /home/me/proj/data/a.txt  (this content first seen there 2026-12-08 16:24:20 UTC)
      ingested  by the build started 2026-12-08 16:24:25 UTC (snap_cd0a681b3cb5, unchanged)
    ```
    `from` lists every path this content was ingested from (`p/` ingest records, D-37), with
    when *this content* was first seen at that path. `ingested` is the latest build that
    ingested the node and whether the content was new in that build. A snapshot is
    timestamped when the build starts, so a first-seen time can be a few seconds later.
  - Every other job without a log now reads `<job> has no log: it was <state> in its latest
    snapshot: <why>` (skipped, blocked).
  - Logs exist for build jobs (built or failed) and for fetches (the stderr of curl/git/tar).
- **Refs:** §7.5 (`xin job log`), D-35 (nix nodes), D-38 (snapshot states);
  `xin-cli/src/log.rs` (`find`).

## A job prints to stdout, but `xin job log env` shows nothing

- **Q:** In catalog, the `env` job prints and also creates a file, but there's no stdout in
  `xin job log env`.
- **A:** The stdout was recorded, but `xin job log` printed only **stderr** by default (stdout only
  with `--stdout`), and `env` writes nothing to stderr. So the user saw an empty
  `── stderr ──` section. Fixed: by default `xin job log` now prints both streams, stdout first
  and stderr last, so errors end up at the bottom:
  ```
  run 1/1  2026-12-08 16:25:51 UTC  0.0s  ok  job env  ih_8388f482f970  x/83/…
  ── stdout of run 1/1 ──
  hello
  …
  ── stderr of run 1/1 (empty) ──
  ```
  - `--stdout` / `--stderr` print just that stream, bare, without a header (they conflict;
    with `--all` each run still gets a header to tell them apart). The run list goes to
    stderr, so `xin job log env --stdout > env.out` captures the log alone. `--list` only lists
    the runs (omitting stdout / stderr).
  - An empty or unrecorded stream is only named: `(empty)` / `(none recorded)`.
  - The two streams are separate files, so how stdout and stderr lines interleaved during the
    run is lost. Keeping that would mean capturing both into one combined log as well.
- **Refs:** §7.5 (`xin job log`), D-37; `xin-cli/src/log.rs`, `xin-cli/src/job.rs` (`JobCmd::Log`).

## A fuzzy job finder (fzf/skim) that shows logs and knows about snapshots

- **Q (feature request):** We want an fzf/skim-enabled job searcher that shows the log output
  and is snapshot-aware.
- **A:** No finder of our own: the shell's Tab completion asks `xin` (D-96). Job ids come one
  path level at a time with their state in the latest build, `job:` completes outputs, and
  `--snap` completes `HEAD~n` and bookmarks. Fuzzy search on top is the shell's (fish's pager,
  zsh's menu select, fzf-tab). See "How do I get Tab completion for job ids?".
- **Refs:** D-96, Q-18; §7.5 (`xin job log`), D-38 (snapshots, `xin snapshot list`/`show`/`diff`).

## Does `xin job log` show the last run? Can I look at another snapshot?

- **Q:** Does `xin job log` show the last run? Can I query another snapshot?
- **A (current behaviour):** `xin job log <job>` looks the job up in the **latest snapshot that has
  it**, takes the job's IH there, and shows the newest run *of that IH* that has logs. All runs of
  the IH are listed, failed ones included.
  - This is the log of the result you have now, not necessarily the job's last run. If the
    latest build was `cached`, the log comes from the run that built it, possibly days ago.
    Runs under an earlier recipe (another IH) aren't shown.
  - Other snapshots work indirectly. `xin job history <job>` lists the job's IH per snapshot, and
    `xin job log ih_<prefix>` shows that IH's runs:
    ```
    $ xin job history env
    2026-12-08 16:30:47 UTC  snap_f9aca911a9d2  * built  ih_b900850f7685  …  [HEAD]
    2026-12-08 16:25:51 UTC  snap_322c7d62ce01  * built  ih_8388f482f970  …
    $ xin job log ih_8388f482f970
    ```
- **Follow-up, decided:** `--snap` (for now, over `env@HEAD~1`). `xin job log env --snap HEAD~1`
  looks the job up in that snapshot: `HEAD`, `HEAD~n`, a bookmark or a snapshot hash prefix,
  as for `xin snapshot show` / `xin snapshot link`. A job that isn't in that snapshot is an error:
  `env is not a job of snapshot d129c101 (see `xin job history env`)`. It combines
  with `--list`, `--all`, `--stdout`/`--stderr`.
  - It lists all runs of the IH the job had in that snapshot, including any later rerun of the
    same IH (e.g. after its output was garbage-collected).
  - `--history` lists the runs of every version the job id had (each IH over the
    snapshots), oldest first like the other lists, and shows the log of the last one: the
    job's last run in the literal sense. It takes a job id only, not `--snap` or `:output`.
    A renamed job starts over (D-95): the old id's runs are under the old id.
- **Refs:** §7.5 (`xin job log`), D-38 (`xin snapshot list`); `xin-cli/src/log.rs` (`find`),
  `xin-cli/src/snapshot.rs` (`latest_job`).

## `xin snapshot list` as a table

- **Q (request):** `xin snapshot list` should output a table.
- **A:** Done. Both forms print a header and aligned columns, newest last (next to the
  prompt, as in a shell's `history`):
  ```
  $ xin snapshot list
                                                          ──── JOBS ────
  TIME (UTC)           SNAPSHOT  REFS  TARGETS  INPUTS  BUILT  CACHED  FAILED
  2026-12-08 16:33:11  fc15c5dd        env           2      1
  2026-12-08 16:33:15  c318a0c4  HEAD  env                         1       1
  (INPUTS = inputs whose content changed since the row above, or that are new)

  $ xin job history env
  TIME (UTC)           SNAPSHOT           REFS  STATE   CHANGED  IH               OUTPUTS              NOTE
  2026-12-08 16:30:47  snap_f9aca911a9d2        built   *        ih_b900850f7685  out=oh_c7254e2345dd
  2026-12-08 16:33:15  snap_c318a0c4f84e  HEAD  failed           ih_5a124c426816                       exit code 127
  ```
  - Beyond the window (`-n`, default 20), a line on top says how many older snapshots
    aren't shown, and the command that shows them.
  - SNAPSHOT is the first 8 hex digits of the snapshot's hash; every command takes it
    (`xin snapshot show fc15c5dd`). REFS holds `HEAD` and bookmark names. TARGETS is `default` when
    the build named none (D-61). SOURCE is the git commit (and dirty flag), or the jj change
    and commit (D-66). INPUTS counts the inputs that changed. JOBS counts the other jobs
    per state, with a column per state that occurs in the rows shown.
  - Columns that are empty in every row shown are left out (SOURCE outside a repository,
    for example).
  - Piped (not a terminal), all three tables are tab-separated with every column, counts as
    numbers, and no decoration; the "older snapshots" hint goes to stderr:
    `xin snapshot list | awk -F'\t' 'NR>1 {print $2, $7}'`.
  - For a job: CHANGED `*` marks a change of outputs from the previous entry. OUTPUTS shows
    the OHs, or the store path for nix nodes. NOTE holds the failure reason, the store the
    job was placed in, or CONFLICT.
- **Refs:** D-38 (`xin snapshot list`); `xin-cli/src/snapshot.rs` (`history`, `table`).

## `xin snapshot bookmark` with an existing name

- **Q (request):** `xin snapshot bookmark <existing-name>` should fail on duplication and need
  `-f`/`--force` to overwrite.
- **A:** Done. Moving an existing bookmark to another snapshot is an error without `-f`:
  ```
  $ xin snapshot bookmark v1
  xin: bookmark v1 already exists (→ snap_e971…); use -f/--force to move it
  $ xin snapshot bookmark v1 -f
  v1 → snap_2e57…
  ```
  - Setting a bookmark to the snapshot it already points to is a no-op, not an error, so
    scripts can repeat it.
  - Moving it with `-f` rewrites its view `xin-results@<name>/` as before.
  - `-f` and `-d` together are rejected.
- **Refs:** D-38, D-55 (bookmark views); `xin-cli/src/snapshot.rs` (`bookmark`).

## `xin snapshot bookmark` (list) as a table, with when it was made

- **Q (request):** `xin snapshot bookmark` should also be a table, and list when each bookmark was made.
- **A:** Done:
  ```
  $ xin snapshot bookmark
  NAME    SET (UTC)            SNAPSHOT           BUILT (UTC)
  latest  2026-12-08 16:42:35  snap_49c333e9c53c  2026-12-08 16:42:33
  v1      2026-12-08 16:42:33  snap_73801ffcfe19  2026-12-08 16:42:30
  ```
  - SET is when the bookmark was set or last moved (`-f`), taken from its ref file's mtime
    (`Store::bookmark_time_ms`). Re-setting a bookmark to the snapshot it already has leaves
    the file alone, so the time stays. BUILT is when that snapshot's build started.
- **Refs:** D-38; `xin-cli/src/snapshot.rs` (`bookmark`), `xin-store/src/history.rs`,
  `history::table`.

## Spec references in `xin --help`

- **Q (request):** Get the spec references (`(D-36)` etc.) out of xin's inline help.
- **A:** Done. The `--help` texts no longer mention D-n. Each reference moved to a plain `//`
  comment above the command's doc comment, so the code still points to the spec (as the
  CLAUDE.md asks) but users don't see it.
- **Refs:** `xin-cli/src/main.rs` (`Cmd`) and each group's module (its `*Cmd` enum).

## `xin snapshot link` help: "only symlinks are ever removed", as opposed to what?

- **Q:** The `view` help ends with "Run again to update; only symlinks are ever removed". As
  opposed to what else that would be removed?
- **A:** As opposed to anything *you* put into the view directory. Re-running `xin snapshot link` (or
  moving a bookmark) replaces the links xin made, but it never deletes regular files or
  directories you added there; it only removes directories its own links leave empty
  (`results::remove_view`). The help now says so: "Run again to update it: stale links are
  replaced, while files and directories you added there are left alone."
- **Refs:** D-55, D-60; `xin-graph/src/results.rs` (`remove_view`).

## Do entries ever leave `xin.lock`? Why aren't ingested nodes in it?

- **Q:** Do we ever remove entries from the lock file? And why don't I see ingested nodes in
  the lock file?
- **A (removal):** Only by hand, with `xin lock update <job>`, which drops the entries that
  job used so the next build pins them again. A build only adds or changes entries, and
  `used_by` only grows. **Decided: the project's lock is never pruned** (D-23 corrected).
  Which entries the graph still uses can't be told from the graph alone (a netbuild's key is
  its recipe, known only once its inputs are built), and a pin dropped by mistake is silently
  re-pinned to whatever the source serves then. What leaves the project is cut down instead:
  `xin store pruned-clone` keeps only the pins the cloned jobs used, which each build's
  snapshot result now records per job (D-100).
- **A (ingest):** The lock holds **TOFU pins**: answers that can drift upstream without anything
  in the project changing (a URL's content, what a nixpkgs revision's attribute evaluates
  to). They are pinned on first use so later builds get the same answer. An ingest node has
  nothing upstream: it is a file in the project, checked on every build (by a stat
  fingerprint, re-hashed only when that changed: see the next-but-one entry). Its "pin" is the file
  itself (and the VCS that tracks it). Which content a build used is recorded per build in
  the snapshot (`outputs.out`, `changed`), and the path ↔ content history is in the store's
  ingest records (`xin job log <ingest node>` shows them).
- **Later:** D-23's pruning belongs to making a store publishable, not tackled yet
  (`design.md` §9).
- **Refs:** D-23 (lock file), D-18 (ingest), D-38 (snapshots carry the lock);
  `xin-store/src/lock.rs`, `xin-graph/src/eval/`.

## Why does a nix pin store `paths` when the flake is already locked?

- **Q:** Why do we store the `paths` inside a locked flake's pin?
- **A:** In principle a locked flake plus `attr`/`expr` already determines the store paths, so
  `paths` is redundant information. It is kept for three practical reasons:
  1. **Speed.** For a remote flake (nixpkgs) the pin answers without evaluating anything
     (D-35). Evaluating a nixpkgs attribute takes seconds per node; reading the lock takes
     nothing. Without `paths`, every build of every project would re-evaluate every tool.
  2. **Drift detection.** Evaluation isn't perfectly stable: a different Nix version, a changed
     `system`, or an impure expression can give another path from the same locked flake. When
     the pinned paths are gone (Nix GC), xin re-evaluates and compares; a different answer is a
     hard error (`PinMismatch`) instead of silently swapping a tool, and with it the IH of every
     job using it.
  3. **Record.** `xin.lock` in git says exactly which store path each tool was, readable
     without Nix, and it is what downstream IHs actually contain.
  - Local flakes (`path:`, `git+file:`) are the exception to (1): their source hash is
    re-checked on every build, and a change re-evaluates and re-pins.
- **Possible improvement:** when pinned paths are missing, xin re-evaluates the flake. It could
  first try to fetch the pinned path itself from a binary cache (`nix-store --realise`),
  which is faster and keeps the exact path even across Nix versions.
- **Refs:** D-35 (nix nodes, TOFU resolution), D-23; `xin-sandbox/src/nix/mod.rs` (`resolve`).

## Are ingested nodes re-hashed on every build?

- **Q:** Coming back to ingested nodes: do we re-hash them every time? Is there no
  inode/size/mtime-based caching at all?
- **A:** There is a stat cache (an earlier answer here said "hashed on every build"; that was
  wrong). Per ingest path, `cache/ingest/<hash of path>.json` holds a **fingerprint** and the
  OH. The fingerprint is a hash over every entry of the file or tree: relative path, size,
  inode, device, mode (type and exec bit), mtime and ctime (with nanoseconds), and symlink
  targets. If it matches and the object is still in the store, nothing is read
  (`Ingested::Cached`, shown as "unchanged"). The fingerprint is taken again after copying, and
  the cache is only written if the data didn't change during the copy.
  - **Granularity is the whole node.** One changed file in an ingested directory means a full
    re-read and copy of the entire tree, not just that file. For large data directories,
    per-file caching (fingerprint → blob per entry) would avoid that.
  - ctime is included, so `touch`, `chmod` or a `git checkout` that rewrites files count as
    changes (a re-hash, but the OH, and with it everything downstream, stays the same if the
    content is the same).
  - `xin watch` polls the same fingerprint to notice edits.
- **Refs:** D-18 (ingest), D-53 (watch); `xin-store/src/ingest.rs` (`ingest_from`, `fingerprint`).

## Aren't large files kept out of the store?

- **Q:** I thought we were not copying large files into the store?
- **A:** That's D-18's second way in, **pinned external sources**, and it is **designed but not
  implemented**. Today every ingest copies the data into `o/` (`ext/` exists in the store but
  is unused).
  - The copy uses `copy_file_range`, which reflinks (shares the blocks, no extra space) on
    btrfs and XFS. On ZFS it is a real copy unless block cloning is enabled (OpenZFS ≥ 2.2,
    `zfs_bclone_enabled`). On ext4 it always is.
  - The design for external sources (D-18, 2.): the data stays where it is. The project store
    records `ext/<sh>/<oh>.json` with the path and a per-file stat list. Recipes refer to it
    by OH only, and the sandbox bind-mounts it read-only where the object would be. Stat
    mismatches force a rehash. Moving the data takes `xin source relocate <oh> <path>`. It
    can't be pushed to closure-complete stores without ingesting it there. GC may drop such
    records freely.
- **Decided (follow-up):** opt-in, as its own node kind: **`xin.ingest` vs `xin.reference`**.
  An ingest copies, and copies anew when the source changes. A reference doesn't copy: its
  content is pinned on first use, and a later change is an error until the user unpins it
  (`xin lock update <job>`). Both track files one by one, so a changed file re-reads only that
  file, not the rest of the folder. Written down as **D-62**, and implemented:
  - `xin.reference("raw/run7", "/data/run7")` (graph kind `reference`). The pin is
    `{"kind": "reference", "path": …}` → `{"oh": …}` in `xin.lock`. The build prints
    `referenced raw/run7 … (pinned in xin.lock | unchanged | re-read changed files; same
    content)`.
  - After a change: `FAILED raw/run7: reference raw/run7 changed: 2 files (changed: a.fq;
    added: c.fq); `xin lock update raw/run7` accepts the new content`. Its dependents are
    skipped. A `touch` (stat changed, same content) is no error.
  - A job reading a reference re-checks it when it exits. If the data changed meanwhile,
    the job fails ("… changed while the job ran: …") before anything is committed.
  - `xin job log raw/run7` says where the data is, which content is pinned, and which build
    checked it.
  - Ingest: a changed file is read and copied; unchanged files are neither read nor copied
    (they are hard links of the previous object's files). A `touch` is no new content.
- **Refs:** D-18, D-62; `docs/content/reference/store-layout.md` (`ext/`, `cache/ingest/`,
  `cache/reference/`); `docs/content/reference/graph-format.md` (`reference`); `xin-store/src/ingest.rs`,
  `xin-store/src/reference.rs`.

## How do I run a script file of the project?

- **Q:** How do I reference a file for a script? `script=xin.ingest(…)` does not work.
- **A (current behaviour):** `script=` takes only the script text, as a t-string, so a node
  there fails ("script must be a t-string …, not Node"). A script file is an input like any
  data: ingest it, then run it from the script text.
  ```python
  qc_py = xin.ingest("scripts/qc", "scripts/qc.py")
  xin.build("qc", script=t"python3 {qc_py} {reads} > report.txt", path=[python])
  ```
  Editing `qc.py` changes its OH, so `qc` rebuilds. A file that only the script uses doesn't
  need `inputs=`: interpolating it declares it.
  - `argv=` can't help: its items must be plain strings, and nothing expands `$in_<name>`
    in them (no shell runs).
- **Decided (D-63), implemented in the spike:** `script=` takes a file node directly, with
  `args=` (a t-string in shell syntax) for its arguments.
  ```python
  xin.build("prep", script=xin.ingest("scripts/prep.sh"), args=t"{raw} out.tsv")
  py.build("qc", script=xin.ingest("scripts/qc.py"), args=t"{reads} report.txt")
  ```
  `xin.build` runs the file with `/bin/sh -e -o pipefail`; a builder with its interpreter (next
  entry). Nothing is substituted in the file, so it stays a normal script you can run and lint
  outside xin. It gets inputs as arguments, or from `/etc/xin/inputs.json` (`inputs=`).
  Shebang lines don't apply.
- **Refs:** D-58, D-63; `xin/xin-py/py/xin/_core.py` (`convert_fields`, `_script`).

## Which shell runs a script, and how do I use another interpreter? Is busybox still a thing?

- **Q:** How do we easily use an interpreter other than … what are we using? The busybox
  sh? Whatever the base provides? Is the busybox even still a thing?
- **A (current behaviour):** whatever the **base** provides. Every build has a base, and there
  is no implicit or project-wide one: `base=` per build, or bound once with
  `sh = xin.with_base(base)`. Without it, the build is rejected. The script runs as
  `/bin/sh -e -o pipefail -c <script>` (D-58). `/bin/sh` is the base's `bin/sh`, and the
  base's `bin/` comes last on `PATH`. The examples use a Nix `buildEnv` of `bashInteractive` and
  `coreutils`, so `/bin/sh` is bash.
  - **Another interpreter:** put it on `PATH` and call it from the script.
    ```python
    py = xin.nix("tools/python", flake=NIXPKGS, attr="python3")
    xin.build("stats", script=t"python3 {stats_py} {table} > stats.txt", path=[py])
    ```
    Or inline, with a heredoc:
    ```python
    xin.build("stats", path=[py], script=t"""
        python3 - {table} <<'EOF'
        import sys; print(sum(1 for _ in open(sys.argv[1])))
        EOF
    """)
    ```
    Inputs reach the program as arguments, or through the environment: each input is
    `$in_<name>` there (the name `{node}` renders to in the script text).
  - **Busybox:** not for projects any more. A static busybox (`XIN_BOOTSTRAP`, ingested by
    `ingest_busybox`) is the base of the Rust sandbox tests, which need one without Nix.
    (D-16 said the graph library adds a "default busybox"; corrected.)
- **Decided (D-63), implemented in the spike: builders.**
  ```python
  py = xin.nix("tools/python", flake=NIXPKGS, attr="python3").builder("bin/python3")
  py.build("deep", script=t"""
      import csv
      for row in csv.DictReader(open({samples}), delimiter="\t"): ...
  """)
  ```
  - The script is in the interpreter's language. The language comes from the program's name
    (`python*`, `Rscript`, `perl*`, `sh`/`bash`); `lang=` overrides it.
  - An interpolated node becomes an expression of that language for its path: a list becomes
    a list, a dict a label → path mapping. `{x:labels}` and `{v:env}` work too, and other
    values are inserted as text (`{name!r}` gives a Python string literal).
  - Paths are read from `/etc/xin/inputs.json`, not the environment: one environment string is
    capped at 128 KiB, so a list of some thousand inputs would stop the job from starting.
    Python (`json`) and Perl (`JSON::PP`) read it with built-ins. R needs `jsonlite` in the
    interpreter's environment
    (`pkgs.rWrapper.override { packages = [ pkgs.rPackages.jsonlite ]; }`).
  - The job writes the code to `/tmp/xin-script.<ext>` and runs it, so errors name a real file.
    The interpreter's node goes on `PATH` first.
  - Language braces are doubled as in every t-string. Inside a Python f-string, `f"{{{x}}}"`
    gives `f"{<path expr>}"`.
  - Example: `examples/08-py-builders`.
- **Refs:** D-16, D-35 (base may be a Nix path), D-58, D-63; `xin-sandbox/src/exec.rs`
  (`bin_sh`), `xin-graph/src/format.rs` (base required), `xin/xin-py/py/xin/_core.py`
  (`Builder`, `LANGS`).

## How do I avoid repeating `base=` on every build?

- **Q:** Every build needs a base. A library is written for one base and the project uses
  another. How does the library make sure its jobs get its own base without writing `base=`
  everywhere?
- **A:** Bind it once with `xin.with_base`:
  ```python
  import xin

  sh = xin.with_base(xin.nix("/qc/tools/base", flake=NIXPKGS, expr="pkgs: pkgs.buildEnv { … }"))
  py = sh.builder(xin.nix("/qc/tools/python", flake=NIXPKGS, attr="python3"), "bin/python3")

  def qc(reads):
      n = sh.build("count", script=t"wc -l < {reads} > n")           # /bin/sh of the base
      return py.build("plot", script=t"print(open({n} + '/n').read())")  # Python, same base
  ```
  - `sh.build(…)` takes everything `xin.build` takes, and a job's own `base=` still wins.
    Type checkers (ty, pyright) check these calls like `xin.build`'s.
  - The builder has the rest of the module too: `sh.ingest`, `sh.reference`, `sh.nix`,
    `sh.tree`, `sh.under`, `sh.read_tsv`, …. A library can use `sh` alone. Types (`xin.Node`)
    stay on the module.
  - The library's jobs get the base the library chose, wherever it is used. There is no
    project-wide default (D-16): it would silently swap a library's base. A caller can still
    change it explicitly: `xin.tree["qc/**"].set(base=…, override=True)`.
  - A build without a base is an error that names the job and where it was declared.
  - To bind other settings as well (`cpus=`, `path=`, `store=`), use
    `functools.partial(sh.build, cpus=4)`. Pyright checks calls through `partial`, but ty
    doesn't yet. A misspelled argument is a run-time error either way ("Did you mean
    'script'?").
- **Refs:** D-16, D-63; `xin/xin-py/py/xin/__init__.py` (`with_base`),
  `xin/xin-py/py/xin/_core.py` (`Builder`).

## How does a library run on the caller's base instead of its own?

- **Q:** With no project-wide base, how do I write a library that uses whatever base the
  project uses? Doesn't every library bringing its own base and tools duplicate everything?
- **A:** Either way works. **Taking the caller's base:** the library declares it once, and the
  caller gives the base where it calls the library:
  ```python
  # lib/qc.py
  NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<qc's rev>")
  sh = xin.with_base(xin.CALLER)

  def qc(reads):
      gawk = sh.nix("/qc/tools/gawk", flake=NIXPKGS, attr="gawk")
      return sh.build("count", script=t"awk 'END {{print NR}}' {reads} > n", path=[gawk])

  # main.py
  with xin.under("qc", base=base):
      qc.qc(reads)
  ```
  - Only `/bin/sh` comes from the caller's base. Other tools come through `path=`, from a flake
    the project can follow (below), so they share the project's packages.
  - Without a base from `under` (or `tree["qc/**"].set(base=…)`), the error says that the
    library takes the caller's base. A plain `xin.build` without a base stays an error even
    inside `under(base=)`: only libraries that declare `CALLER` take it.

  **Owning its base:** the library's scripts' tools are in its base by construction. The
  caller controls which nixpkgs revision it comes from:
  ```python
  # lib/qc.py
  NIXPKGS = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<qc's rev>")
  sh = xin.with_base(xin.nix("/qc/tools/base", flake=NIXPKGS, expr="pkgs: pkgs.buildEnv { … }"))

  def qc(reads):
      return sh.build("count", script=t"wc -l < {reads} > n")

  # main.py: every flake named "nixpkgs", the libraries' too, uses this one
  xin.project.follow("nixpkgs", "github:NixOS/nixpkgs/<project rev>")
  ```
  - Duplication comes from revisions, not bases: bases from one revision share all their
    packages (a `buildEnv` is just links), and identical base recipes are one node.
  - Without a `follow`, each library keeps its pin, and xin warns when one name has several
    pins, listing where each was declared.
  - Following can break a library that was tested on another revision. That is the caller's
    explicit choice, as with Nix flakes' `follows`.
  - Tools work the same way: `path=[xin.nix("/qc/tools/gawk", flake=NIXPKGS, attr="gawk")]`
    follows too.
- **Refs:** D-16, D-64, D-65; `xin/xin-py/py/xin/__init__.py` (`flake`, `follow`,
  `with_base`, `CALLER`).

## What is `.xin/py/`?

- **Q:** What's the `.xin/py/` directory in my project for?
- **A:** It's for editors and type checkers only; evaluation doesn't read it.
  - `xin/__init__.pyi` and `py.typed` are stubs for the `xin` module, which is built into the
    `xin` binary rather than installed. They give completion, hover docs and type checking.
  - `<name>.py` is a symlink for each module `xin.use` loaded (to the file, or into the
    store for a job's output), so `import qc` resolves in the editor too.
  - Point your checker at it (`pyproject.toml`: pyright `extraPaths`, ty `extra-paths`,
    pyrefly `search-path`).
  - Every evaluation rewrites it. You can delete it, and you shouldn't commit it (`.xin/` is
    ignored).
  - In a copy made with `cp`, the stubs may be outdated, because they're rewritten only when
    they're older than xin. Delete `.xin/py/xin/__init__.pyi` to force a rewrite.
- **Refs:** D-59; `xin/xin-py/src/lib.rs` (`py_tree`: the `.xin/py/` tree),
  `xin/xin-py/py/xin/_stubs.py`.

## How do I see the Python program behind a snapshot?

- **Q:** How can I view the Python input (`main.py`, the libraries) that a snapshot was
  built from?
- **A:** Every snapshot keeps the files the graph was made from (D-66): the program, its
  `xin.use` modules, and the files read with `xin.read_*`.
  ```
  $ xin snapshot show HEAD~1
    vcs     jj rqpppuwp 5a25a7afa6  (op dbcb3ee7bbd0)
    graph   oh_61dc3e183720  (--graph prints it)
    sources main.py, stats.py  (--source <path> prints one)
  $ xin snapshot show HEAD~1 --source main.py      # main.py as it was
  $ xin snapshot show HEAD~1 --graph               # the graph it produced
  ```
  - The files are stored as content-addressed objects: an unchanged file costs nothing
    extra. They are kept as long as the snapshot is in the history.
  - `vcs` is the version-control state. In a jj repository it is the working-copy commit,
    which has exactly the files of that moment (`jj file show -r 5a25a7afa6 main.py`), and the
    jj operation (`jj --at-op dbcb3ee7bbd0 …`). In git it is the commit, with `(dirty)` if
    there were uncommitted changes.
  - Snapshots from before D-66, and hand-written graphs, have no sources: use `--graph`.
- **Refs:** D-38, D-53, D-66; `xin-graph/src/snapshot.rs` (`begin`), `xin-cli/src/snapshot.rs`
  (`show`, `show_file`).

## What glob syntax does `xin.tree[...]` take?

- **Q:** speaking of `xin.tree`, can you document the glob syntax?
- **A:** A pattern matches **whole job ids** (`align/sample_07`) the way gitignore matches
  paths:

  | Pattern | Matches | Example |
  |---|---|---|
  | `*` | any characters within one segment (not `/`) | `align/*` → `align/s1`, not `align/s1/bam` |
  | `**` (a whole segment) | zero or more segments | `a/**/b` → `a/b`, `a/x/y/b`; `**/report` → `report`, `qc/a/report` |
  | `?` | one character, not `/` | `s?` → `s1`, not `s10` |
  | anything else | itself | `.`, `+`, `-`, `_` are literal |

  - **The whole id must match:** `align` matches only the node `align`, never `align/s1`.
  - **No character classes or alternatives:** no `[ab]` or `{a,b}`. Job ids can't contain
    those characters anyway. For alternatives, use one `tree[...]` per pattern.
  - **`**` only as a whole segment:** `qc**` is an error (write `qc*/**` or `qc/**`). A
    trailing `/**` matches everything below, not the node itself: `qc/**` matches `qc/a`
    and `qc/a/count`, not `qc`. `**` alone matches every node.
  - **No regular expressions:** job ids are structured paths, and globs cover them. For
    something globs can't say, use several `tree[...]` calls.
  - **Relative to `under`:** inside `with xin.under("qc"):`, `tree["*/count"]` means
    `qc/*/count`. A leading `/` makes a pattern absolute (`tree["/tools/*"]`).
  - **Matched when the graph is written,** not when `tree[...]` is called, so nodes declared
    later are included. A pattern that matches no node is an error, with where it was used.
  - **Where patterns are used:**
    - `xin.tree[pat].set(**fields)` changes every matching node (the fields of `build`);
    - `xin.export(name, xin.tree[pat])` exports their `out`.
  - **Two `set`s that match the same node** may not both set one field to different values
    (rule 2): mark the one that should win with `override=True`.

  ```python
  xin.tree["align/*"].set(cpus=8, memory="32G")       # every sample's alignment
  xin.tree["qc/**"].set(store=lab)                    # everything below qc/
  xin.tree["**/report"].set(trace=True)               # every job named report, at any depth
  xin.export("figures", xin.tree["plots/*"])
  ```

## Where can `xin.tree[...]` be used?

- **Q:** speaking of tree, where can it be used? Obviously in export, but otherwise?
- **A:** In two places only:
  - **`xin.tree[pat].set(**fields)`** changes every matching node: resources, `store`,
    `base`, `script`, any field of `build`. A field that is already set needs `override=True`.
  - **`xin.export(name, xin.tree[pat])`** adds their `out` to an export (D-61).

  A selection is not a list: you can't iterate over it, take its `len`, use it as a build's
  input or `read` it. It is matched when the graph is written, after the program has run, so
  there is nothing to iterate over while it runs. To give a job many nodes as inputs, collect
  them in a Python list where you declare them. That way a job's inputs are visible where it
  is declared.
  - The CLI takes the same globs, quoted so the shell leaves them alone: `xin build 'align/*'`
    (every match, in `xin-results-adhoc/`), `xin job history '**/report'` (with a JOB column),
    `xin push lab-server 'qc/**'`. They only pick what to build, show or push, never what
    the graph is. A pattern that matches nothing is an error.

## How do I see a job's script?

- **Q:** I don't see how I'd easily get the script: the log shows the output, and entering a
  failed job has it, but that's a big gun.
- **A:** `xin job show <job>` (D-70): the job's state, outputs, base, every input with the job
  it comes from, env, its latest run, and the script as it ran. `--script` prints only the
  script:
  ```
  $ xin job show total
  job      total
  state    built  (snapshot 2156e7e1)
  inputs   counts_1  count/a/count  oh_bf16359d54d9
           counts_2  count/b/count  oh_3ed8a743772b
  ran      2026-12-09 15:13:18 UTC, 0.0s, ok  (1 run(s): `xin job log total --list`)
  script   (/bin/sh -e -o pipefail; `xin job show total --script` prints only this)
    awk '{s += $1} END {print s}' $in_counts_1/n.txt $in_counts_2/n.txt > total.txt
  ```
  - Everything about one job is under `xin job`: `show`, `log`, `enter`, `accessed`,
    `history`. `xin job enter` works on built jobs too, with writable copies of their
    outputs that are removed on exit.

## I `xin.use` a git fetch of my helper library, but it isn't in `xin.lock`?

- **Q:** I load shared helpers with `xin.use(xin.fetch(…, git=…, rev="<commit>"))`. The code
  is pulled fine, but there's no entry for it in `xin.lock`.
- **A:** By design. `xin.lock` records what an input that can move turned out to be on its
  first build (trust on first use, D-23): a branch, a tag, a URL without `sha256`. A full
  commit can't move: like an explicit `sha256`, it *is* the pin, in the xinfile. There is
  nothing to lock, and a later build with it never touches the network.

  For a library that evolves independently of the projects using it, name a branch instead:
  the lock then holds the commit, and the project upgrades on purpose:
  ```python
  xin.use(xin.fetch("xinkit", git="https://github.com/TyberiusPrime/xinkit.git", rev="main"))
  from xinkit import nixR
  ```
  - The first build resolves `main` and pins its commit in `xin.lock` (`xin lock list`).
  - Later builds use that commit, even after `main` moves.
  - `xin lock update xinkit` moves to the current `main`; the change shows in the lock file's
    diff and in the snapshots.

  So: a commit in the xinfile means upgrading by editing the code; a branch plus the lock
  means upgrading with `xin lock update`, with the xinfile unchanged.
- **Refs:** D-23 (TOFU), D-39 (fetch nodes: "without `sha256` or a commit, …"), `xin.use`.

## What name do I `import` after `xin.use`?

- **Q:** I fetched my helpers with `id="xin_helpers"` from a repository called `xinkit`, and
  have to `import xin_helpers`. Where does the module's name come from?
- **A:** From what you `use`, unless you give `name=`:
  - a project file or directory: its name without `.py`. `xin.use("lib/qc.py")` →
    `import qc`, `xin.use("helpers")` → `import helpers`;
  - a node (a fetch, a build's output): the last segment of its job id, with `-` and `.`
    turned into `_`. `xin.use(xin.fetch("tools/xin-kit", git=…))` → `import xin_kit`. The
    repository's or URL's name plays no part.
  - `name=` overrides either: `xin.use(xin.fetch("helpers", git=…), name="xinkit")` →
    `import xinkit`.

  The name must be a Python identifier. A node's output that is a directory needs an
  `__init__.py` (a package) or a `<name>.py` inside it (that module).
- **Refs:** D-59 (imports are `xin.use`), D-75 (how the code reaches the program), `xin.use` in `xin/xin-py/py/xin/__init__.py`.

## Which flakes can `with_` configure ("nixpkgs-shaped")?

- **Q:** What does "nixpkgs-shaped" mean? Would a flake that only takes overlays, and no
  config, still work, and what would it look like?
- **A:** It depends on the flake's package set, the one `pkg` and
  `expr` use (`legacyPackages.<system>`, or else `packages.<system>`). The flake doesn't
  have to be nixpkgs.
  - **Config** (`allow_unfree=`, `config=`) needs a package set that is a nixpkgs instance:
    one made by importing nixpkgs. Such a set knows its source (`pkgs.path`), its
    `overlays` and its `config`, so xin imports that nixpkgs again with your config and
    with the flake's overlays followed by yours. That covers nixpkgs, its forks, and
    flakes that re-export `import nixpkgs { overlays = [ … ]; }`.
  - **Overlays alone** need only an extensible package set. xin uses `appendOverlays` on a
    nixpkgs instance, and `extend` (`lib.makeExtensible`) or `overrideScope`
    (`lib.makeScope`) on a set built by hand. The flake's set is extended without
    importing anything again:
    ```nix
    legacyPackages.${system} = lib.makeExtensible (self: {
      tool = …; report = … self.tool …;
    });
    ```
    `f.with_(overlays=[t"final: prev: {{ tool = prev.tool.override {{ … }}; }}"])`
    then rebuilds `report` against the new `tool`.
  - **A plain set** (`packages.<system> = { a = …; b = …; }`) can't be configured or
    overlaid. `with_` on it fails with an error that names the flake; `pkg` and `expr`
    still work.
- **Refs:** D-89; `Packages` in `xin/xin-py/py/xin/_nix.py`; test `package_sets` in `xin/xin-cli/tests/program.rs`.

## How do I say which jobs are alike (job groups) from `xinfile.py`?

- **Q:** Is there a Python API for job groups (`meta.group`), or only the JSON format?
- **A:** Both. `xin.build`, `xin.netbuild` and a builder's `.build`/`.netbuild` take
  `group="align"` (job id syntax), written as `meta.group`. Without it, a job made from a
  t-string template gets an automatic group from the template's shape and inputs, not from
  the values filled in: `<parent>/t-<12 hex>`, so `align/s01..s96` from one template are one
  group however their parameters differ. A job with neither (e.g. hand-written JSON) gets the
  graph's own automatic group, `<parent>/*~<12 hex>` of the recipe's shape. Execution
  records carry the group; estimates (time, memory) use it.
  ```python
  for s in samples:
      xin.build(f"align/{s}", script=t"bwa mem {ref} {reads[s]} > $out/out.bam", group="align")
  ```
- **Refs:** D-53; `build_node` in `xin/xin-py/py/xin/_core.py`; `BuildNode::group` in
  `xin/xin/xin-graph/src/format.rs`.

## A job can't be made deterministic. What now?

- **Q:** `xin check` says a job differs, and the tool can't be fixed (no seed, nondeterministic
  threading I can't turn off). There is no way to accept the conflict. What can I do?
- **A:** Stop treating that result as something to compute: keep one result and make it data.
  1. Copy a result out of the store, ideally the one the rest of the project was built with:
     `xin snapshot link --jobs HEAD kept` links every job's outputs at `kept/<job>/<output>`,
     then `cp -rL kept/<job>/out data/<job>`. (Run this before a build that is blocked by the
     conflict. That build doesn't link the job any more; `--jobs` on an older snapshot
     (`HEAD~1`) still does.)
  2. Replace the job with an ingest of that copy: `xin.ingest("<job>", "data/<job>")`, or
     `{"kind": "ingest", "drv": {"path": "data/<job>"}}`. Keep the id and the jobs that use it
     don't change.
  An ingest commits through the same scan as a build's output, so the copy is the **same
  object** (OH). The jobs that use it have the same inputs, so the same recipes (IHs): their
  results are kept, nothing downstream runs again, and `xin check` can check them. A job with
  several outputs becomes one ingest per output (its users' recipes name OHs, not job ids, so
  they still don't change). Commit the copy, or keep it where the project's data lives: it is a
  source now, with no claim to be reproducible.
- **Refs:** D-93; test `a_kept_result_ingested_replaces_a_nondeterministic_job` in
  `xin/xin-cli/tests/check.rs`.

## Relative and absolute job ids: what does `xin.under` change?

- **Q:** Inside `with xin.under("qc/a"):`, which ids get the prefix and which don't? Some
  helpers' nodes end up under it and others don't.
- **A:** An id is **relative** unless it starts with `/`. A relative id is put under the
  innermost `under` prefix; an absolute one ignores every prefix (the `/` is dropped). What
  catches people out is the nodes whose id you don't write yourself. Inside
  `with xin.under("qc/a"):`:

  | declared | job id |
  |---|---|
  | `sh.build("count", …)` | `qc/a/count` |
  | `sh.build("/shared/x", …)` | `shared/x` |
  | `with xin.under("b"): sh.build("z", …)` | `qc/a/b/z` (prefixes nest) |
  | `with xin.under("/top"): sh.build("y", …)` | `top/y` (an absolute prefix starts over) |
  | `xin.ingest("data/r.txt")` (one argument) | `data/r.txt`: **not** prefixed |
  | `xin.ingest("raw", "data/r.txt")` (an id given) | `qc/a/raw` |
  | `xin.ingest("/data/hg38.fa")`, `xin.ingest("../x")` | an error: only a relative path inside the project can be its own id; name it |
  | `xin.ingest("hg38", "/data/hg38.fa")` | `qc/a/hg38` |
  | `xin.ingest("/ref/hg38", "/data/hg38.fa")` | `ref/hg38` |
  | `xin.reference(…)` | the same as `ingest`, case for case |
  | `nixpkgs.pkg("gawk")` (no `id=`) | `nixpkgs/gawk`: **not** prefixed |
  | `nixpkgs.pkg("jq", id="myjq")` | `qc/a/myjq` |
  | `nixpkgs.with_(under="mytools").pkg("sed")` | `qc/a/mytools/sed`: a relative `with_(under=)` is relative to the `under` where the package is declared |
  | `xin.literal("cfg.txt", …)`, `xin.fetch("src/x", …)` | `qc/a/cfg.txt`, `qc/a/src/x` |

  Note the two meanings of a leading `/` in `ingest` and `reference`: with one argument it
  starts a filesystem path (an error: a path outside the project needs an id), with two it
  makes the *id* absolute. Data from outside the project, such as a reference genome, is
  usually the same for every use, so give it an absolute id: `xin.ingest("/ref/hg38",
  "/data/hg38.fa")`. With a relative one, each `under` that declares it makes another node.

  Ids you *name things by* are relative too: `xin.node("count")`, `xin.tree["co*"]` and
  `xin.export("qc", "count")` all mean `qc/a/count` there.

  The rule behind the exceptions: `under` is for things that exist once per use (a library's
  jobs, run for sample a and again for sample b). Things that are the same wherever they are
  used should be one node, so their default ids are absolute: a file of the project
  (`ingest`/`reference` named by their path) and a package (`/<flake name>/<attr>`). Give
  them an id of your own and it is relative like any other. Libraries follow the same rule:
  xinkit puts its tools and downloads at absolute ids (`/uv2nix/tools/uv`,
  `/src/pypi/<name>/<version>`) and the environment itself at a relative one
  (`uv2nix/<date>/env`).

  If one recipe ends up under several ids and one of them is a relative id under a prefix, xin
  warns: ``warning: one ingest recipe under 2 job ids: data/r.txt, qc/a/raw (called inside
  `under`? an absolute id starts with `/`)``. The usual cause is a helper declaring a shared
  tool with a relative id, called inside `under`.
- **Refs:** D-59 (the tree path is the job id; `under`), D-64, Q-10; `absolute_id`, `under` and
  `same_leaves` in `xin/xin-py/py/xin/_core.py`, `_data` in `xin/xin-py/py/xin/__init__.py`.

## What do I lose when I rename a job?

- **Q:** If I rename a job (change its id, nothing else), does it run again? What history is
  tied to the old name?
- **A:** It doesn't run again: results are found by the recipe (IH), not by the id. What is
  keyed by job id:
  - **`xin snapshot diff`** pairs it up: a job gone and a job new with the same IH (the only
    such pair for that IH) is one line, `~ tally   renamed from count`.
  - **`xin job history <id>`** lists a job's states over the snapshots by id: the runs before
    the rename stay under the old id (`xin job history count`).
  - **Resource estimates** (the memory a run reserves, the wall time for scheduling) come from
    the latest snapshot that has the job's id: its IH, then that IH's execution records. After
    a rename the next snapshot records the new id with the same IH, so nothing is lost. Only a
    rename *and* a recipe change in one edit lose the link; then the estimate comes from the
    job's group (same parent path and the same kind of script, D-53), and if the parent path
    changed too, from the default until it has run once.
  - **The result view** lays exported jobs out by id, so the link moves (`xin-results/tally`).
  - **`xin watch`** keeps a running job only if its id and recipe are both unchanged: a job
    renamed while it runs is cancelled and evaluated again under its new id.
  Not keyed by id: results and claims, execution records and `xin check`'s evidence (all by
  IH), and lock pins (by what is downloaded).
- **Refs:** Q-10, D-46, D-53, D-61; `diff` in `xin/xin-cli/src/snapshot.rs`, `learn` in
  `xin/xin-graph/src/eval/estimates.rs`; test `a_renamed_job_is_one_line_in_a_diff` in
  `xin/xin-cli/tests/snapshot.rs`.

## How do I get Tab completion for job ids?

- **Q:** Can the shell complete job ids, exports and snapshots for me?
- **A:** Yes, in bash, zsh and fish. Add one line to the shell's startup file (`xin --help`
  shows them):
  - bash (`~/.bashrc`): `source <(COMPLETE=bash xin)`
  - zsh (`~/.zshrc`): `source <(COMPLETE=zsh xin)`
  - fish (`~/.config/fish/config.fish`): `COMPLETE=fish xin | source`

  On Tab the shell asks `xin`, which reads the project in the current directory: job ids
  (with their state in the latest build, in fish and zsh), exports, `job:output` after a
  colon, `HEAD`, `HEAD~n` and bookmarks for `--snap`, remotes for `push`. Ids come one level at
  a time like paths: `xin job log al<Tab>` gives `align/`, then the jobs in it. It completes
  from the project in the current directory, not from a `--store` given on the line.
- **Refs:** D-96, Q-18; `xin/xin-cli/src/complete.rs`; test
  `tab_completes_job_ids_and_snapshots_from_the_store` in `xin/xin-cli/tests/snapshot.rs`.

## Can I unexport what a library exported?

- **Q:** A library exports nodes I don't want among my results. Can I unexport them?
- **A:** Yes, three ways, from fine to coarse:
  - `xin.unexport(name, *what)` takes out of an export what was added to it: a node or job
    id (the whole job), an output, a glob, or another export. It applies after all additions,
    so it can come before the library call. Taking out what isn't there is an error.
    ```python
    xin.unexport("default", xin.tree["qc/*/plot"])
    ```
  - `under(…, export=)` says where the exports made inside go: `False` nowhere, `"qc"` all
    into `qc`, or by name, `{"default": "qc", "plots": False}`. A name the dict doesn't
    mention is an error unless it has `"*"` (`"*": True` keeps the rest), so a library's new
    export doesn't slip into yours.
    ```python
    with xin.under("qc", export={"default": "qc", "*": False}):
        qclib.run(reads)
    ```
  - An export can take in another: `xin.export("default", xin.exports["qc"])`.

  Watch out without any of these: export names aren't prefixed by `under`, so a library's
  `export=True` goes into your `default`, and once a `default` export exists, a plain
  `xin build` builds only what is in it.
- **Refs:** D-98, D-61, D-65; `xin/xin-py/py/xin/_core.py` (`under`, `unexport`,
  `ExportOp.remove`, `export_jobs`); test `library_exports_mapped_nested_and_removed` in
  `xin/xin-cli/tests/program.rs`.

## A job's resource usage, the stderr of one particular run, and paths from any view

- **Q:** How do I report a job's resource usage? `xin job history` doesn't show it and
  `xin job log` doesn't either. And with `xin job log`, how do I get the stderr of just one
  particular run? And can `job log` / `job history` take `xin-results-<export>/…` paths (links
  into the store)?
- **A:** Usage was measured for every run (cgroup v2, D-32) but only stored in the execution
  record (`resources.used`). Now (D-103):
  - Each line of `xin job log <job> --list` shows CPU time and peak memory beside wall time:
    `run 1/2  … UTC     12.3s  cpu    45.2s  peak    3.1 GiB  ok  job …`.
  - `xin job show <job>` has a `used` line for the latest run: CPU (user, system), peak memory
    of the memory reserved, bytes read/written, peak processes, OOM kills.
  - `xin job log <job> --run N [--stderr]`: run N of the list (with `--history`, numbered over
    all versions), preceded by its `used` line on stderr.
  - Both commands take a path into the store through any view (`xin-results-<export>/…`,
    `xin-results@<bookmark>/…`, a file inside an output). `job history` maps it to the job that
    has the object as an output and says so: `xin-results-mine/j/f: output out of job j`.
- **Refs:** D-32, D-37, D-103; `xin-cli/src/log.rs`, `xin-cli/src/job.rs`,
  `xin-cli/tests/failed.rs`.

## Does anything ever remove snapshots?

- **Q:** `xin gc` removes results, but nothing ever removes the snapshots, short of a
  `xin store pruned-clone` and a move, right?
- **A (current behaviour):** Right. Snapshots are kept as metadata forever (D-21, §4.6); GC
  only decides which of them keep their *outputs* alive (HEAD, bookmarks, the activity window,
  D-41). It never deletes `s/` snapshots, `refs/history/` entries, `d/` recipes, `p/`
  realisations, `x/` execution records or `l/` logs, and it keeps the graph, lock and program
  source objects of *every* snapshot alive, so that any old snapshot can be rebuilt. The only
  way to drop history today is a pruned clone (one snapshot, cut down to the jobs kept) that
  replaces the store.
- **Now (D-105):** `xin store prune` forgets the snapshots GC no longer keeps the outputs of
  (or, with `--before DATE`, those made before a date); HEAD, bookmarks and snapshots a
  `xin-results@…/` view is named after stay. With them go the recipes, records and logs of
  jobs no kept snapshot has and whose results are gone, and the failed runs of every job that
  succeeded later. Each gap in the history gets a marker that `xin snapshot list` and
  `xin job history` show. It asks first (`-y`), `-n` only reports, and `xin store gc` afterwards
  frees the objects only the pruned snapshots needed. (`xin gc` became `xin store gc`, D-104.)
- **Refs:** D-21, D-41, D-66, D-104, D-105; `xin-store/src/gc.rs`, `xin-store/src/history_prune.rs`;
  test `prune_forgets_snapshots_and_failed_runs_that_later_succeeded` in
  `xin/xin-cli/tests/snapshot.rs`.

## How does xin keep the Nix paths of a `nix` node alive?

- **Q:** As far as I understand it, nix nodes get linked into the nix store, and we then
  register them as gc roots, is that correct?
- **A (current behaviour):** Almost; the direction is the other way round. Nix evaluates and
  realises (builds or substitutes) the paths into the host's `/nix/store` itself; xin never
  builds them and, in the default `rooted` mode, copies nothing. xin then puts a symlink *in
  the xin store*, `roots/nix/<nix-basename>` → `/nix/store/<hash>-<name>`, created with
  `nix-store --realise <path> --add-root <link>`, which registers it as an *indirect* Nix GC
  root (Nix records the link's location in `/nix/var/nix/gcroots/auto`).
  - Only the *requested* paths get a root; Nix keeps the rest of each closure alive. Every path
    of the closure still gets an import record in `n/<sh>/<nix-basename>.json` (`mode: rooted`).
  - Because Nix remembers where the link was, a moved xin store leaves the roots dangling:
    `xin store attach` re-registers them.
  - In a shared store the paths are protected first, so a concurrent `xin store gc` doesn't
    release a root that is being added.
  - `xin store gc` removes the `roots/nix` links no live path needs any more; Nix's own GC
    may then collect those paths.
  - **Now (D-106):** `xin store nix archive` copies the paths into the store (`copied`: an
    object bind-mounted back at its `/nix/store` path, independent of the host's Nix), drops
    their roots, and also copies what they were made from: derivations, plain sources,
    downloads (fixed-output derivations) and the flake's sources. `xin store pruned-clone`
    warns about paths that are still only rooted.
- **Refs:** D-14, D-35, D-42, D-106; `xin-sandbox/src/nix/mod.rs` (`import_rooted`, `reregister_roots`),
  `xin-sandbox/src/nix/archive.rs`,
  `xin-store/src/gc.rs`.

## Two store names for the same path

- **Q:** What happens with `xin.project.store("shared", pathXY)` and `xin.project.store("other_shared", pathXY)`,
  the same path under two names?
- **A (current behaviour, since D-130):** One store under two names. The graph parser makes the
  second name an alias of the first (same path, compared by components); jobs naming
  `other_shared` are placed in `shared`, and `xin store list` shows `also named other_shared`.
  Their ids must agree (an id given once is the store's).
  - Before D-130, `xin build` refused when it opened the stores:
    `stores "shared" and "other_shared" are the same store (<store_id>)`.
  - Two *different* paths that lead to one store are still refused when the stores are opened:
    the message says to declare both with the same path.
  - That check compares the stores' ids: an attached store that is the project store itself is
    refused too (`store "shared" is the project store itself`); for that,
    `xin.project.store("shared", local=True)` (D-129).
- **Refs:** D-42, D-129, D-130; `xin-graph/src/format.rs` (`parse_stores`, `parse_store_name`),
  `xin-store/src/shared.rs` (`open_attached`), `xin-py/py/xin/_core.py` (`declare_store`).

## Profiling a graph program

- **Q:** How can a user profile their `xinfile.py`? Isn't there a new sampling profiler in Python
  (3.15 only)?
- **A (current behaviour, since D-131):** `xin eval --profile` (or `xin build --profile`) runs the program under cProfile,
  prints your functions by cumulative time and everything by own time, and writes
  `.xin/profile.pstats` (snakeviz, `python -m pstats`). Before D-131, and still as alternatives:
  - **py-spy from outside:** `py-spy record --subprocesses --idle -- xin build` samples the
    program's child (`xin py-child`, inside bwrap) along with xin; `--format raw` or `speedscope`
    for a flame graph. Frames of code from `xin.use(node)` show the store path's hash as the file.
    This is how `dev/larger` was profiled (`State.check`, `user_stack`, the graph's send).
  - **Python 3.15's sampling profiler** (`python3 -m profiling.sampling`, PEP 799: `run`,
    `attach`, `dump`, `--live`) exists (3.15.2 is in nixpkgs), but the program runs on xin's
    embedded 3.14: `attach` to the child fails ("Failed to find the PyRuntime section"), and a
    3.15 sampler would also need a 3.15 target.
  - cProfile inside the program needed `_lsprof`, which the sandbox didn't bind (D-76) until
    D-131.
- **Refs:** D-75, D-76, D-131; `xin-py/py/xin/_run.py` (`_send_profile`), `xin-py/src/lib.rs`
  (the allowed `lib-dynload` modules).

## A node inside a literal's text

- **Q:** Why can't a literal's t-string contain a node (`ssh_keys: "{get_aspera()}/share/…"`)?
  Isn't a literal just a text file being written?
- **A:** It is just a text file, and that's the reason. A literal runs nothing: its files are
  written at evaluation and its identity is the hash of that text (OH). A node has no fixed path
  to write: in a job it's mounted at its input's place in the sandbox, which is known only when a
  job runs with it as an input. A literal has no inputs, so it would also have no edge to the
  node (nothing would keep it in the store or mount it). Put the node's path in where it is
  known, in the job's script:
  - write a placeholder in the literal (`ssh_keys: "@ASPERA@/share/…"`) and substitute it in the
    script: `sed "s|@ASPERA@|{aspera}|" {config} > config.yaml`; or
  - pass the value on the tool's command line instead of the config file, if the tool allows it.
- **Refs:** D-85; `xin-py/py/xin/_core.py` (`render_text`).

## What `args=` is

- **Q:** Why must `args=` be a t-string? Aren't args just passed to the script on its command line?
- **A (since D-133):** `args` is a list, one item per argument, added to the command line:
  `args=[reads, "out.txt", t"--min={cutoff}"]`. Text is quoted, so the shell doesn't split or
  glob it (`"*"` and `"a b"` arrive as they are). A node is its path, a list of nodes one argument
  per path, and a t-string is one argument made of its parts. Before D-133 it was one t-string in
  shell syntax, which the shell parsed.
  - Use it for a script that's a file (`xin.ingest("scripts/x.sh")`), where nothing is
    substituted, or to keep an inline script's text the same across many jobs (`"$1"` in the
    script, the value in `args`), so that a long one is stored once (D-128).
- **Refs:** D-63, D-133; `xin-py/py/xin/_core.py` (`render_args`, `_check_args`).

## Keeping a `nix` node's paths in the xin store

- **Q:** Can xin keep what a `nix` node provided in its own store, rather than relying on
  `/nix/store`?
- **A:** Yes, but only on request. By default a Nix path is **rooted**: xin adds a Nix GC root
  under `.xin/store/roots/nix/` and nothing is copied, so the store depends on the host's
  `/nix/store`. `xin store nix archive [JOB…]` (`-n`: only list what it would do) turns the
  `nix` nodes of `xin.lock` into **copied** imports: each path of the runtime closure becomes an
  ordinary xin object, checked against Nix's NAR hash. Jobs then mount it at its
  `/nix/store/…` path without asking Nix, even after Nix collected it. It also keeps what the
  path was made from: the derivations, the upstream downloads (FOD outputs) and the flake's
  sources with all its inputs. xin's GC and pruned clones keep all of it; a pruned clone warns
  about paths that are still only rooted. `xin push` always sends Nix paths as copies, so a
  server's store is self-contained.
  The archive also keeps Nix's build log, which `xin job log <nix node>` then reads from the
  store.
    `xin store nix restore` puts copies back into a Nix store (D-194).
  - **Not yet:** checking that a rebuild from the archive works and gives the same bytes
    (planned: `xin store nix verify --rebuild`, D-192). `xin store nix verify` checks
    that every copy is there and undamaged, with `--eval` also that a rebuild has all it starts
    from (D-193). Copies aren't deduplicated across paths: two
    nixpkgs revisions cost two copies of the source.
- **Refs:** D-14, D-35, D-50, D-100, D-106; `xin-sandbox/src/nix/archive.rs`,
  `xin-store/src/nix.rs`, `xin-cli/tests/nix_archive.rs`.

## What `lookup` in the status line means

- **Q:** What is `lookup` in the status line?
- **A:** Builds whose inputs are all done and that are now being checked for an existing
  result, before xin decides whether they must run. The ready builds are looked up together, in
  one wave: first in the project store, then in each attached store (a hit there is glued into
  the project store), then on each remote. After the lookup each build is either done (found),
  waiting for a download (`dl`, the remote had it), or queued to run. On local stores it's over
  quickly. Slow remotes make it last longer.
- **Refs:** D-42, D-47, D-50; `xin-graph/src/eval/lookup.rs` (`lookup_wave`),
  `xin-graph/src/eval/engine.rs` (`look_up`).

## Are partial downloads garbage-collected?

- **Q:** `xin.fetch` keeps partial downloads around. Do we GC those?
- **A:** Yes. The downloads that survive a stopped process are store objects pulled from a
  remote. They sit in `cache/partial/<oh>`, each with a `.lock` file. `xin store gc` removes
  every partial that no running process holds and reports the count (`partial:`). `xin store
  locations makeitso --remove` also runs a GC, but that one removes only the objects it names
  and leaves partials alone. Nothing else removes them: no age limit, and no
  cleanup when the store is opened. One that is never resumed stays until the next GC.
  A URL `fetch` node doesn't resume. It downloads into a stage in the process's `tmp/`
  directory, which is removed when the stage is dropped or the process ends. If the process
  dies, the next process to open the store removes that directory.
  Why a URL fetch doesn't resume: the remote path controls both ends. The object's key and
  the hash of every file are known before the download starts, so each resumed byte can be
  checked. A URL fetch has at most one sha256 for the whole file, and none before it is pinned.
  curl `-C -` sends a plain `Range` with no `If-Range`, so if the file changed on the server, the
  two halves get joined without any warning. D-39 lists resumable URL downloads under "not yet".
  Decided (2026-12-18): we won't add resuming for URL fetches.
- **Refs:** D-39, D-51; `xin-sandbox/src/fetch.rs` (`download`), `xin-store/src/store.rs` (`Store::partial`, `clear_partials`, `recover`),
  `xin-store/src/gc.rs` (`gc`), `xin-remote/tests/fetch.rs`.

## When are reads sent and answered?

- **Q:** Does async collect all futures and hand them off at the first `await`, or only when no
  coroutine can continue?
- **A:** Only when no coroutine can continue. A read is queued as soon as it's made
  (`start_read` appends to the pending list) and schedules `_check` on the event loop. The first
  `await` only suspends its coroutine. `_check` reschedules itself while the loop's ready queue
  is non-empty, so it acts only when every task is blocked: it sends all pending reads to xin in
  one `read` message, then asks for answers (`wait`). Since D-139 each read is answered as soon
  as its own job is done, while the rest keep building in one build for the whole program run
  (each batch of reads a new version of its graph); before, a round answered all of them at
  once, when all were built. Reads of ingest and reference nodes need no build. `xin.use(node)`
  waits for its job in the same build. Under `xin eval` each batch is still a child
  `xin build`, answered when it ends.
- **Refs:** D-67, D-74, D-126, D-139; `xin-py/py/xin/_core.py` (`start_read`),
  `xin-py/py/xin/__init__.py` (`_check`), `xin-py/src/lib.rs` (`Parent::serve`, `asked`,
  `settled`), `xin-cli/src/build.rs` (`Rounds::serve_reads`), `xin-cli/src/program.rs`
  (`Builds::children`).

## What "a literal with several files" is, and why `inputs=` gets the directory

- **Q:** What is "a literal with several files"? And why is a one-file literal the file in a
  script but the directory in `inputs=` and Nix expressions?
- **A:** A literal's output is always a directory, even for one file: a store object is named
  by its hash, so a lone file would lose its name (`pyproject.toml`). Passing a dict gives
  several files in that one directory, for when a job needs a small tree:
  `xin.literal("py/spec", {"pyproject.toml": t, "src/env/__init__.py": ""})`.
  With one file, scripts, `args=` and reads take a shortcut: `{pyproject}` renders as
  `$in_pyproject/pyproject.toml`. `inputs=` and Nix expressions don't render text. They name
  store objects, which are mounted (or put in Nix's store) as a whole, and a path inside an
  object can't be an input (`.path()` is refused there too). So they get the directory, and
  the script or Nix code adds the file name: `"$in_cfg/cfg.toml"`, `"${inputs.cfg}/cfg.toml"`.
- **Refs:** D-85; `xin-py/py/xin/_core.py` (`literal_file`, `_one_file`, `_ref`).

## What `xin.project.follow` reaches

- **Q:** Does `xin.project.follow` only affect top-level definitions, or can I override individual
  flakes?
- **A:** It matches flakes by name, and names are global: `xin.project.follow("nixpkgs", url)` changes
  every `xin.flake("nixpkgs", …)`, the project's and every library's, wherever it was declared
  (also before the `follow`, as long as nothing was read from it yet). There is no way to make
  one library follow and another not; a library that must keep its own pin uses another name.
  It doesn't reach into a flake's own inputs either: a flake `xin.flake("labtools", …)` whose
  `flake.lock` pins its own nixpkgs keeps that one. Only flakes declared with `xin.flake`
  follow. To replace a flake's own input, override it where the flake
  is declared: `xin.flake("labtools", url, override_inputs={"nixpkgs": nixpkgs})`; with the
  `nixpkgs` flake as the value, following `nixpkgs` moves it too.
- **Refs:** D-64, D-141, Q-19; `xin-py/py/xin/_core.py` (`State.follow`, `State.flake_url`).

## Are nodes no export needs left out?

- **Q:** Do we prune nodes that don't end up in the closure of the export being built?
- **A:** From the build, yes; from the graph, no. `xin.json` has every node the program
  declared. A build runs only what its target needs: `Graph::target` gives the export's jobs
  and what they depend on, and the evaluation walks only from those (`topo_order` with
  targets), so other nodes aren't resolved, fetched, evaluated by Nix or run. But they are
  still checked, since the whole graph is: a missing base, an unknown store, a cycle or a
  missing ingest path in a node nothing exports still fails the program.
- **Refs:** D-61; `xin-graph/src/format.rs` (`Graph::target`, `topo_order`),
  `xin-graph/src/eval/run.rs`, `xin-py/py/xin/_core.py` (`State.resolve`, `State.graph`).

## Does `HashKind` being an enum mean "match one kind, else error" everywhere?

- **Q:** `HashKind` is an enum; doesn't that produce lots of "match just one kind, otherwise
  panic/error" code?
- **A:** No. Each kind is its own type: `Oh`, `Ih`, `Blob`, `Snap`, `Log`, `Lock`
  (`xin_store::hash`). Store functions take the kind they mean (`object_path(&Oh)`,
  `recipe(&Ih)`, `snapshot(&Snap)`, `read_log(&Log)`), so passing an `ih` where an `oh`
  belongs doesn't compile. Reading one, from a string (`Oh::parse`) or in a serde record
  (a field typed `Oh`), refuses another prefix with `IdError::WrongKind`. Nothing matches on a
  kind to pick one out. The untyped `Id` (with `HashKind`) is left only where several kinds
  are really accepted: `xin job log`'s hash-prefix lookup (an `oh_` or an `ih_`), and helpers
  like `Value::id` and the CLI's `short`, which take any id. Generic code uses the `TypedId`
  trait, e.g. `Value::encode_with_id::<Ih>()`.
  Until 2026-12 ids were untyped and functions relied on parameter names; the switch found a
  test that passed an `oh` as an `ih`.
- **Refs:** D-25; `xin-store/src/hash.rs` (`TypedId`, `typed_ids!`), `xin-cli/src/log.rs`
  (`find`).

## What happens when a job has a claim but its outputs aren't in `o/`?

- **Q:** A job has its claim in `r/` (and the manifests in `m/`), but its output objects are
  gone from `o/`. What does a build do?
- **A:** It runs the job again. The lookup counts a claim as a hit only if every output is
  there (`has_object`: the manifest *and* `o/`), so the job runs, and its outputs are claimed
  against the existing claim: the same bytes put the object back (`same output as before`),
  and the run's execution record counts as one more reproduction for `xin check report`.
  Other bytes are a conflict: they go to `<ih>.alt/`, the build fails at that job, and the
  jobs that use it are skipped (`its input … is conflicted`), so nothing runs on outputs that aren't
  the job's result. Until 2026-12 the build that found the conflict still ran them; only the
  next build blocked. `xin check report` and `xin check diff` work without the objects, since
  they read claims, execution records and manifests; `xin snapshot link` leaves such a job out.
  So a pruned clone without the job outputs is something a plain `xin build` checks:
  `xin store pruned-clone --leave-out builds` makes one (D-144).
- **Refs:** D-22, D-93; `xin-graph/src/eval/lookup.rs` (`lookup_wave`), `xin-store/src/store.rs`
  (`has_object`, `claim`), `xin-graph/src/eval/check.rs` (`result`), `xin-graph/src/eval/mod.rs`
  (`Status::ok`), `xin-cli/tests/prune.rs`.

## Is `xin store gc --before` in UTC, like the snapshot list?

- **Q:** `xin snapshot list` shows `TIME (UTC)`. Is the time given to `xin store gc --before`
  read in UTC too?
- **A:** Yes, since 2026-12-21. `--before 2026-11-30` (or `2026-11-30 14:00`) is a UTC time (a
  date alone means 00:00 UTC), so a time copied from `snapshot list` cuts where it shows. The
  retention window's days (today, the last active day, …) are UTC calendar days too, and shell
  completion shows snapshot times in UTC. Until then all three used the local time zone while
  every listing showed UTC, so away from UTC a cut-off copied from the list was off by the
  UTC offset.
- **Refs:** `xin-cli/src/store/gc.rs` (`GcArgs::before`), `xin-cli/src/store/prune.rs`
  (`utc_time_ms`), `xin-store/src/keep.rs` (`utc_day`), `xin-cli/src/complete.rs`
  (`snapshots`).

## Does a job's runtime include hashing its outputs? Is hashing counted as CPU use?

- **Q:** When xin reports how long a job ran, does that include hashing (committing) its
  outputs? And is that hashing counted in the job's CPU usage?
- **A:** No, for now. A job's times cover only its own processes. `wall_ms` stops when they
  exit, and `cpu_user_us`/`cpu_system_us` come from the job's cgroup. Scanning, hashing and
  committing the outputs happens after that, in xin's own process, so it is in neither number
  (`xin job show`, `xin log`). Only the live status line includes it, because it times the
  whole task and reads the CPU of the whole scope.
- **Refs:** `xin-sandbox/src/exec.rs` (`run_build_into`: `wall`, `cg.usage()`, `commit_from`).

## What's the safe way to move a store, keeping its hard links?

- **Q:** What's the safe way to move a store, the one that keeps the hard links hard links?
- **A:** A store's hard links all stay inside that one store: outputs share big files with
  their inputs (D-164), and a changed re-ingest shares its unchanged files with the earlier
  object. On the same filesystem, plain `mv` keeps them, because it only renames. Across
  filesystems, plain `mv` copies the store with its links intact but then fails to delete the
  source, because objects are read-only. That leaves a half-deleted old store behind. Copy
  instead with `cp -a` (or `rsync -aH`; without `-H` every link becomes a separate copy), then
  remove the old store with `xin store rm --yes <old>` and run `xin store attach`. Do this
  while no xin process uses the store.
- **Refs:** D-26, D-164; `docs/content/how-to/move.md`; `xin-store/src/seal.rs` (`link_over`),
  `xin-store/src/ingest.rs`, `Store::destroy`.
