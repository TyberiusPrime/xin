---
title: Combine several projects
weight: 25
---

# Combine several projects

You have several finished projects, say one per sequencing run, and want one report over all of
them. `xin.nest` takes a whole project into yours: its jobs join your graph, and you use its results
like those of your own jobs.

```text
study/
├── xinfile.py
└── runs/
    ├── batch1/        a project: xinfile.py, xin.lock, data/, …
    └── batch2/
```

```python
runs = [xin.nest(name, f"runs/{name}") for name in ("batch1", "batch2")]
sh.build("all", script=t"cat {[r['counts'] / 'n.tsv' for r in runs]} > all.tsv", export=True)
```

The projects need no preparation, and know nothing of yours. Each is a folder with an `xinfile.py`: a
[clone of a snapshot](../history/), a git submodule, a colleague's directory.

## Name their results

`r["counts"]` is what that project shows as `results/counts`. For another of its exports, what it
has in `results-qc/plot`, write `r.exports["qc"]["plot"]`. If a job exports several outputs, name
the one you want, again as it is in the folder: `r["fig/pdf"]`.

Its jobs are below the name you gave: `batch1/counts`. `xin job show batch1/counts`, `xin build
batch1/counts` and the like work as for your own.

## Show them in your results

They aren't in your `results/` unless you say so:

```python
xin.nest("batch1", "runs/batch1", export=True)            # default → default, qc → qc
xin.nest("batch1", "runs/batch1", export="batches")       # all into results-batches/
xin.nest("batch1", "runs/batch1", export={"default": "default", "*": False})
```

They are below the name there, too: `results/batch1/counts`.

## What gets built

Only what your results need. If `batch1` was built before, nothing is: xin looks into its store as
well. What is missing is built into *your* store.

Everything runs as `xin build` in that folder would run it: with its paths, its modules, its flakes (your
`xin.project.follow` doesn't reach in) and its `xin.lock`. New pins are written to that lock, so
the project gives the same results on its own.

Intermediates are kept as in the project itself: a job that is `ephemeral` there is here, too. To
drop more of them, mark them from here: `xin.node("batch1/sorted").set(ephemeral=True)`. What
the project's own store has isn't copied into yours, but used where it is.

`xin watch` rebuilds when the nested programs or their data change, and your snapshots keep their
programs and locks with yours.

## Change something in one

As for [a library](../library/), when it is taken in:

```python
xin.nest("batch1", "runs/batch1", cpus=8, replace={xin.node("batch1/tools/samtools"): my_samtools})
```

or afterwards, by id or pattern:

```python
xin.node("batch1/align").set(memory="64G")
xin.tree["batch*/**"].replace(xin.node("batch1/tools/samtools"), my_samtools)
```

To give it other data, replace the node of its data, by a job that writes a file of the same name:

```python
trimmed = sh.build("trimmed", script=t"trim {raw} > reads.fq")
xin.tree["batch1/**"].replace(xin.node("batch1/data/reads.fq"), trimmed)
```

This changes what its *jobs* get. What its program reads itself, with `await xin.read`, stays as it is.

The folder isn't touched by such changes: a changed download or netbuild is pinned in your `xin.lock`.

## Limits

- It takes a folder, not a node: `xin.nest("x", xin.fetch(…))` is an error. A project
  has a lock and results, which a download lacks. Clone a remote project first.
- A project can't nest itself, directly or through another. The same folder under two names is fine.
- To reuse *functions* rather than results, write [a library](../library/).
