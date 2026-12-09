# Spike: Python as the graph language (D-59)

Throwaway, like `spikes/rune-graph/`: a standalone crate outside the `xin/` workspace. It
checks whether D-59 holds up in practice before anything goes into xin-graph. It answers the
questions below and then gets deleted or rewritten. It doesn't get extended.

## What it is

A Rust host (`xin-py-spike`) that uses pyo3 to embed Python 3.14 and runs a project's
`main.py` in a child process. The child produces `xin.json` and hands IFD requests to the parent.
The parent runs `xin build <targets>` for them, as the Rune spike's `ifd_round` does. The real
integration with the evaluator's waves is out of scope.

```
xin-py-spike <project dir>         # writes <project>/xin.json, prints the files it was made from
xin-py-spike --watch <project dir> # re-evaluates on change and prints the time per evaluation
```

## Examples (ports, for a direct comparison with Rune)

1. `examples/pipeline`: port of `spikes/rune-graph/examples/pipeline` (ingest, nix, builds,
   a second module via `xin.use`).
2. `examples/chunks`: port of `spikes/rune-graph/examples/chunks` (data IFD in two rounds:
   groups and names, then counts per group). It contains the awk scripts that broke Rune.
3. `examples/under`: a small library subtree (`lib/qc.py`) used twice under different
   prefixes and mutated (rule 5), with a glob mutation of resources (rule 4).
4. `examples/builders` (not a port): scripts in Python and Perl (D-63), inline and as files with `args=`;
   a shell file run by `xin.build`.

The same data and graph shape as in the Rune examples, so the resulting `xin.json` files can be
diffed against the Rune spike's output (they should differ only where the design differs).

## Steps

1. **Embedding.** pyo3 (a version that supports 3.14) and the stdlib from the dev shell's
   nixpkgs. Initialise through `PyConfig`: isolated, UTF-8 mode, fixed hash seed, `sys.path` =
   stdlib + the spike's `xin` package. Run `main.py`. Measure the time from exec to the first
   line of user code.
2. **The child.** Fork or re-exec into bwrap: project read-only, no network, cleared
   environment, a pipe to the parent. Parent and child exchange length-prefixed JSON messages,
   as `xin store receive` does. Tracing with D-57's tracer is optional (step 8).
3. **The `xin` module** (Rust, exposed through pyo3), with a thin Python layer where that is
   simpler:
   - `xin.nix`, `xin.ingest`, `xin.reference` (D-62), `xin.fetch`, `xin.build`, builders (`node.builder("bin/python3").build(…)`, D-63), with keyword arguments and typed
     stubs (`.pyi`); fields are validated at the call, and errors carry the user's stack;
   - the tree: `xin.tree[path]`, mutation of `drv`/`meta` fields, glob mutation, `under(prefix,
     subtree)`, explicit override;
   - `resolve()`, run implicitly at the end of the program.
4. **t-strings.**
   - `script=` accepts only `Template`; `__str__` and `__format__` of nodes and outputs raise
     an error.
   - Interpolations: a node or output declares an input; a plain value is inserted as text; `{v:env}`
     passes it through env. Indentation is stripped from the literal parts.
   - Try **both** ways of inserting a node (a literal relative path vs `$in_<name>`) on the chunks
     example and compare the D-53 groups each one produces.
5. **Data IFD.** `async def main()`, `await xin.read(node, path)`, `asyncio.gather`. A blocked
   read becomes a request to the parent; the reply resolves the future. Rule 3: reading freezes,
   and mutating something frozen fails with both stacks.
6. **Imports.** `xin.use("lib/helpers.py")` and `xin.use(node)`. Write `.xin/py/` and a
   `pyrightconfig.json` / `[tool.ty]` entry so that a language server resolves the modules; check
   by hand in an editor.
7. **Restricted stdlib.** Start from a deny list enforced by the import system (`socket`,
   `subprocess`, `random` unseeded, `time`, `uuid`, `secrets`, raw `os.listdir`/`glob`), plus
   the builtins `xin.read_csv`, `xin.read_tsv`, `xin.read_json`, `xin.read_toml`, `xin.ls`
   (sorted). Write down what an allow list would have to contain; that decides the stdlib
   question.
8. **Tracing (optional).** Run the child under D-57's seccomp tracer and print the files the
   evaluation opened. Compare that with what the loader itself knows.
9. **Lints.** The loader runs the AST checks for implicit concatenation and loop-variable
   closures; ruff (`ISC`, `B023`) and a type checker (ty, pyrefly) run on the examples. Time both.
10. **Watch latency.** Re-evaluate on every save: time cold start against a fork server (a warm
    parent with the `xin` module imported, forked per evaluation).

## Questions it must answer

- How do the chunks example's awk and sed scripts read with `rt"""…"""`? Does `{{ }}` hurt in
  practice?
- Literal path or `$in_<name>` for interpolated nodes?
- Do the four mutation rules fit together without surprises? Is "reading freezes" too strict
  for real IFD code?
- Evaluation time per save: cold start, fork server, the type checker beside it. The target is
  "done before the eyes reach the output window": a few hundred ms.
- How much of the stdlib is left after restriction? Is a deny list enough, or does it have to
  be an allow list?
- Does the pyo3 + nixpkgs stdlib combination hold up (the version fixed at xin's build time)?
- Does a language server find `xin.use` modules through `.xin/py/`?
- Error quality: an unknown keyword, a bad label, a conflicting mutation, a mutation after a
  read. Each should point at the user's line.

## Running it

```
./build.sh                                   # Python 3.14 from the pinned nixpkgs; precompiles py/xin
XIN=<path to xin> target_claude/release/xin-py-spike examples/chunks   # IFD needs a xin binary
target_claude/release/xin-py-spike --watch examples/under
./check_errors.sh                            # every examples/errors/* case and its message
```

`examples/big` is a synthetic 10 000-sample graph for timing (it doesn't build).

## Out of scope

Integration into xin-graph, xin's packaging format, the real wave scheduler, Windows/macOS,
performance of large graphs (10 000 nodes: worth one measurement at the end, nothing more).

## Results (2026-12-07)

**It works end to end.** `pipeline` and `chunks` generate graphs that xin builds, with the
same results as the Rune spike. `chunks` needs two IFD rounds, as in Rune. pyo3 0.27.2
with Python 3.14.2 from the pinned nixpkgs worked on the first try: an isolated `PyConfig`,
hash seed 0, the stdlib's home baked in at build time, and an rpath to libpython.

**Latency is not a problem; no fork server is needed yet.** A cold evaluation, from starting
bwrap to `xin.json` written, takes 21–30 ms: the interpreter 3–4 ms, `import xin` 13–18 ms and
the program 2–4 ms. Getting there took three changes, which xin-graph should keep:
- asyncio is imported only when `main` is `async def` (asyncio alone costs 33 ms);
- stacks come from `sys._getframe`, not `traceback`, whose `_colorize` import costs 10 ms;
- `py/xin` ships precompiled `.pyc` files, because the sandbox is read-only and nothing is
  written.

At scale, `examples/big` (10 000 samples, 30 002 nodes) evaluates in 0.57 s and takes 0.73 s
wall, including 8 MB of JSON. That took caching effective fields and compiled glob patterns;
before the caching it was 0.9 s. About 19 µs per node remain, mostly the per-node validation
round trip to Rust.

**t-strings: the awk scripts read well.** In `rt"""…"""`, `$`, `\t` and `\n` pass through
untouched. The only tax is doubling awk's braces (`{{ }}`), which is far milder than Rune's
`\$` and `\\t`. Python 3.14 also closes a trap by itself: a t-string next to a plain
literal is a `SyntaxError`, and `Template + str` is a `TypeError`.

**A literal path can't be inserted for `{node}`.** The generator doesn't know an upstream's OH
before it is built, so a literal path would need xin to substitute placeholders when it
resolves the recipe. That is a graph-format change. The spike inserts `$in_<name>`, which ties
scripts to xin's environment interface in any language (`os.environ["in_x"]` in Python).
Because plain values (`{n}`) change the script text, the generator sets `meta.group` itself:
the job id's parent *as declared* (without the `under` prefix) plus a hash of the template's shape. Jobs
from one template are then one group, also under different prefixes.
`node.path("bin/perl")` (also on outputs) names a file inside an output: `{perl}` becomes
`$in_perl/bin/perl`. The input is still the whole output; the path is script text only, so it
can't be an input (`examples/errors/path-as-input`, `path-escapes`).

**What gets built: the exports (D-61).** An export is a named list of jobs, like a flake's
`outputs`: `xin.build(..., export=True)` adds a job's `out` to `default`, `export="qc"` to `qc`,
`export={"pdf": True}` chooses outputs; `xin.export(name, node, node.out("pdf"), "job/id",
xin.tree["qc/*"])` adds after the fact (ids and globs are resolved when the graph is written).
`xin build` builds `default` into `xin-results/`, `xin build qc` builds `qc` into
`xin-results-qc/` (`examples/under`):
- Jobs appear at their job id, or at `<job id>/<output>` when they export more than `out`.
- A job id inside another one of the same export (`align` and `align/s1`) is an error with
  both stacks (`examples/errors/export-collision`); so is exporting a node without an `out`
  without naming outputs (`examples/errors/export-without-out`).
- Without a `default` export, xin builds every node and shows those nothing else uses, nix
  nodes included: a catalog's unused tools are then built too. Declare a `default` export to
  build only what it needs.
- Declaring is still idempotent: the same job id with the same arguments returns the same
  node; other arguments are an error showing the differing fields and every declaration site
  (`examples/errors/redeclared-differently`).
- An id starting with `/` is absolute: a tool stays one node inside any `under`. The same leaf
  recipe (`nix`, `fetch`, `ingest`) under several ids gets a warning, which catches a catalog
  function with a relative id used inside `under` (`examples/errors/tool-under-prefix`).
- A catalog has to select one output (`attr="gawk^out"`): many packages also have `man`, and a
  nix node must select exactly one store path.
- IFD rounds build an export of the outputs they read (`xin-ifd`), into
  `xin-results-xin-ifd/`, so the user's views stay as they are.

**Input names** come from the interpolated expression (`{samples}` gives `samples`). A template
built in a loop repeats an expression with other values; those inputs are named after the job
they refer to (`means`), but the first one keeps the expression's name (`job`). That's a wart
to fix in xin-graph: name all of them after the job.

**The mutation rules work as designed, with one refinement.** Rule 3 freezes only `drv` (the
recipe): changing `meta` (resources, placement) after a read can't change what was read.
Conflicts don't depend on order: two writes to a field conflict unless their values are equal;
an override beats a plain write; two overrides conflict. A pattern that matches no node is an
error, which catches typos in globs.

**Restriction without seccomp.** Three Python-level pieces did the job:
- an import guard that applies only to user modules (stdlib internals may still import `time`);
- an audit hook that refuses process and network events;
- sorted `os.listdir`/`os.scandir`.

The same audit hook's `open` events give the list of files the graph was made from, and with it
`xin watch`'s watch set, so D-57's tracer isn't needed for that. The sandbox stays the real
boundary. A deny list was enough for these examples; whether xin needs an allow list remains
open.

**Loader traps:**
- A cached `.pyc` would skip the lint, so the loader always compiles user code from source.
- `made_from` must leave out `__pycache__`.

**Editors and checkers:**
- `.xin/py/` plus `extra-paths` in `pyproject.toml` works with **ty**. `.xin/py/xin/` holds
  **stubs** (`__init__.pyi`) that the binary generates from the loaded library: the public API
  with types and docstrings, without the internals. They are rewritten when the binary or the
  library is newer (32 ms); `xin-py-spike --stubs <dir>` writes them anywhere. The `xin.use`
  modules are symlinks.
  - In the stubs, `set(**fields: Unpack[Fields])` is written out as keyword parameters. That
    reads better in a hover, and ty then catches a misspelled field (`node.set(scirpt=…)`),
    which it missed against the source. All 6 planted errors are caught.
  - The docstrings are written for users of the API: a module overview, `build`'s
    interpolation rules and fields, `under` and `use` with examples. Attribute docstrings
    (`id: str` followed by `"""…"""`) are read from the source, because Python drops them.
- **pyrefly 0.48 can't parse t-strings yet.**
- pyright wasn't tested (not installed).
- **ruff:** select `ISC001`/`ISC002`; `ISC003` *recommends* implicit concatenation, which is
  the opposite of our rule. Ignore `E501`, since scripts are long.
- ruff and ty take about 20–40 ms per example, cheap enough to run beside every evaluation.
- Opening the examples in an editor by hand has not been done.

**Error messages** (`./check_errors.sh`): every case points at the user's line, and the rule
errors show both places: a conflicting set, a change after a read (direct or by glob), an
unknown field, a bad label, a dangling reference, an f-string or a plain `str` as a script,
implicit concatenation, a loop-variable closure, a forbidden import, an import without
`xin.use`, and `os.system`.

**Not done:** running the child under D-57's seccomp tracer (the audit hook covered its
purpose), a fork server (not needed at 30 ms), the packaging format, integration with
xin-graph's waves (the spike uses one `xin build` per IFD round, like the Rune spike), and
pyright.
