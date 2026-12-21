---
title: Start a project
weight: 2
---

# Start a project

## In a new directory, or an existing one

```console
$ xin init myproject        # or `xin init` inside the directory
```

It writes:

- `xinfile.py`: an example program, if there is none. It's never overwritten.
- `pyproject.toml`: settings for editors and checkers (pyright, ty, ruff): Python 3.14 and
  the `xin` stubs in `.xin/py/`.
- `.gitignore` entries for what xin generates: the views (`/results/`, `/results-*/`, `/results@*/`) and `xin.json`. `.xin/`
  ignores itself.

`xin init` is safe to run again, for example in a fresh clone, where `.xin/py/` is missing.

## Put it under version control

Commit `xinfile.py`, the modules it loads, your data (or the scripts that fetch it),
`pyproject.toml` and **`xin.lock`**. The lock holds the pins of everything that was
resolved on first use: tool versions, downloads, referenced data. Without it, a fresh clone
resolves them again and may get something else.

Don't commit `xin.json` (written by each build), `results*` (links into the store) or
`.xin/` (the store).

## Get your editor to know `xin`

Point your editor's Python at 3.14 or later (the program uses t-strings) and open the project
directory: the settings in `pyproject.toml` make `import xin` resolve to the stubs in
`.xin/py/`, with each function's documentation.

## Choose what `xin build` builds

`xin build` builds the `default` export. Put jobs into it with `export=True`, or with
`xin.export("default", …)`:

```python
report = sh.build("report", script=t"…", export=True)
xin.export("default", xin.tree["plots/*"])
```

Without a `default` export, `xin build` builds every job, and `results/` shows the ones
nothing else uses. Ingested and referenced data nothing uses is left out: it is in the project
already.

Other exports are built by name: `xin build figures` builds the export `figures` into
`results-figures/`. A job id or a pattern works too: `xin build 'align/*'`, into
`results-adhoc/`.

## Use a graph without Python

`xin build -f graph.json` builds a graph written in JSON, by hand or by another tool. The
format is in [the graph format](../../reference/graph-format/).
