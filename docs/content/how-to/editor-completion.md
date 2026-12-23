---
title: Get completion for your scripts' packages in the editor
weight: 16
---

# Get completion for your scripts' packages in the editor

Your scripts run in an environment the graph program builds: a uv2nix virtualenv from
[xinkit](../xinkit/), a `python3.withPackages` from nixpkgs, or anything else with Python
modules in it. Your editor doesn't know about that environment, so `import pandas` in
`scripts/stats.py` is unresolved and nothing completes. One line in `xinfile.py` fixes that:

```python
async def main() -> None:
    env = await UV2Nix(nixpkgs, hash_seed=0).env("2025-10-30", ["pandas", "scipy"])
    xin.project.editor(env, root="scripts")
    python = sh.builder(env, "bin/python3")
    python.build("stats", script=xin.ingest("scripts/stats.py"), args=[table])
```

`xin.project.editor(python, root="scripts")` does the same: a builder stands for the node its
interpreter is in. `root` is a directory of the project (required). The files below it see the environment's
packages; the rest of the project stays as it was (`xinfile.py` still sees xin itself and
Python 3.14). `language` is `"python"`, the only one so far.

## What xin does

After the program has run (`xin build`, `xin watch`, `xin eval`), xin builds the node, into
`.xin/views/xin-editor/`, whatever you build otherwise. That view keeps it from being
garbage-collected. The first time, that is a full build of the environment; after that, a
cache hit.

Then `pyproject.toml` gets an execution environment for pyright and basedpyright:

```toml
[[tool.pyright.executionEnvironments]]
root = "scripts"
pythonVersion = "3.12"
extraPaths = ["/nix/store/…-python-env/lib/python3.12/site-packages"]
```

The path is the output itself: a `/nix/store/…` path for a Nix node (the same on every machine
that builds the same environment), `.xin/store/o/…` for a xin build. So the line changes when
the environment does, and the commit says which environment your editor used. Restart the
language server if it doesn't pick the change up by itself.

A second entry has the same settings, with that path as its `root`: pyright chooses the
settings by where a file is, and the packages' own files (pandas importing `pandas.core`) are
not under `scripts/`. Without it, `import pandas` resolves, but what pandas defines is
Unknown.

An output with `lib/python3.X/site-packages` gets that directory and `pythonVersion = "3.X"`;
an output without one (a directory of modules) is put in `extraPaths` as it is.

## Several directories

One call per directory; deeper directories may see another environment:

```python
xin.project.editor(py_env, root="scripts")
xin.project.editor(old_env, root="scripts/2024")
```

xin puts its entries first, deeper roots first, since pyright uses the first entry whose
`root` holds the file. Your own `executionEnvironments` entries stay, after xin's; one for a
root that `xin.project.editor` names is replaced. Remove the call and the next evaluation removes its
entry (xin keeps the list of the roots it wrote in `.xin/editor.json`).

## Editors and checkers

- **pyright, basedpyright, and editors that use them** (VS Code's Pylance, Neovim and Helix
  with `basedpyright-langserver`, Zed): nothing else to do, they read `pyproject.toml` at the
  root of the workspace. Open the project's root, not `scripts/`: in a workspace of its own,
  `scripts/` has no `pyproject.toml`.
- **ty** isn't configured: its configuration has one environment for the whole project.

If the build fails, xin warns and leaves `pyproject.toml` as it was.
