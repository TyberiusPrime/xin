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
3. `examples/mount`: a small library subtree (`lib/qc.py`) mounted twice under different
   prefixes and mutated (rule 5), with a glob mutation of resources (rule 4).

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
   - `xin.nix`, `xin.ingest`, `xin.fetch`, `xin.build`, with keyword arguments and typed
     stubs (`.pyi`); fields are validated at the call, and errors carry the user's stack;
   - the tree: `xin.tree[path]`, mutation of `drv`/`meta` fields, glob mutation, `mount(prefix,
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

## Out of scope

Integration into xin-graph, xin's packaging format, the real wave scheduler, Windows/macOS,
performance of large graphs (10 000 nodes: worth one measurement at the end, nothing more).
