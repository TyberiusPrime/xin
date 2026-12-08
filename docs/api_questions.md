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
  - `xin build` prints `FAILED <job>: <why>` followed by
    `logs: xin log <job>    inspect: xin failed enter <ih>`.
  - `xin log <job>` lists the runs on stderr and prints the latest run's **stderr** to stdout.
    `--stdout` prints stdout instead, `--all` prints every run, `--list` only lists them.
    The argument may also be `<job>:<output>`, an OH or IH prefix, or a path in the result view.
  - The failed run's *outputs* (not the logs) are kept, writable, at
    `<store>/failed/<ih>/<ts>-<rand>/<output>`. `xin failed enter` reopens the sandbox on them.
- **Open:** print the tail of stderr directly under the `FAILED` line, so the common case
  needs no second command?
- **Refs:** D-34 (failed builds), D-38 (snapshots record failed jobs), §7.2 Logs,
  §7.5 / `xin log`; `xin-sandbox/src/exec.rs` (capture), `xin-cli/src/main.rs` (FAILED line).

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
    `f"…"` / `str()` are errors, as for nodes. *Open, low priority:* the user isn't sure
    `inputs=` needs to be that strict. It could be allowed there, e.g. `$in_x` pointing at
    the sub path, which would need a graph-format addition.
  - It doesn't check that the file exists; a typo shows up when the job runs.
- **Side note:** a nixpkgs attribute with several outputs (perl has `out` and `man`) has to pick
  one: `attr="perl^out"`. Otherwise the nix node fails and lists the outputs (next entry).
- **Refs:** D-59 (Python graph spike); `spikes/python-graph/py/xin/_core.py` (`SubPath`,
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
- **Refs:** D-35 (`nix` nodes); `xin-graph/src/eval.rs` (`several_outputs`),
  `xin-store/src/nix.rs` (`NixPath::name`).

## `xin log tools/base` says "tools/base was resolved in its latest snapshot": what does that mean?

- **Q:** `xin log tools/base` → `xin: tools/base was resolved in its latest snapshot`. What is it
  trying to tell me?
- **A:** That `tools/base` is a **nix node**. "Resolved" is its state: Nix provided a store path,
  and xin ran nothing for it, so xin has no log. The old message just printed the state word.
  It now says so, and asks Nix (`nix log <path>`) whether it has a build log and where from:
  ```
  xin: tools/perl is a nix node: Nix provided /nix/store/…-perl-5.40.0; xin ran nothing for it, so xin has no log.
  Nix has its build log (from https://cache.nixos.org): nix log /nix/store/…-perl-5.40.0
  ```
  "from daemon" means it was built on this machine. Without a log anywhere, the second line
  reads `Nix has no build log for it either`.
  - The check asks Nix exactly as the user would, so binary caches are included: that can mean
    a network request (about 0.3 s), but only on this error path.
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
- **Refs:** §7.5 (`xin log`), D-35 (nix nodes), D-38 (snapshot states);
  `xin-cli/src/log.rs` (`find`).
