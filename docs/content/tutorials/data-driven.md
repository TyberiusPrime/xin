---
title: "3. A graph that follows the data"
weight: 30
---

# A graph that follows the data

So far you wrote each job by hand. In this tutorial the program reads your table and
declares one job per group, whatever groups the table has. The jobs are Python scripts, and
they go into an export of their own.

It goes on with the project from [the last tutorial](../history-and-failures/).

## A Python to run scripts with

Add this to the end of `xinfile.py`:

```python
python = sh.builder(nixpkgs.pkg("python3"), "bin/python3")
```

`nixpkgs.pkg("python3")` declares the package `python3` from your nixpkgs as a node
(its job id is `nixpkgs/python3`). `sh.builder(…, "bin/python3")` makes a *builder*:
`python.build(…)` declares jobs whose scripts are Python, run by that interpreter, on the
same base as `sh`.

## Read the table in the program

Below it, add a function `main`:

```python
async def main() -> None:
    rows = await xin.read_tsv(samples)
    groups = sorted({row["group"] for row in rows})

    for group in groups:
        with xin.under(f"groups/{group}"):
            python.build(
                "summary",
                script=t"""
                    import csv, statistics
                    with open({samples}) as f:
                        weights = [float(r["weight"]) for r in csv.DictReader(f, delimiter="\\t")
                                   if r["group"] == {group!r}]
                    with open("summary.txt", "w") as out:
                        print({group!r}, len(weights), round(statistics.median(weights), 2), file=out)
                """,
            )

    xin.export("groups", xin.tree["groups/*/summary"])
```

Piece by piece:

- When `xinfile.py` defines `async def main()`, xin runs it after the rest of the program.
  There, `await xin.read_tsv(samples)` reads the table's rows. The program never opens files
  itself: it reads through nodes, so xin knows what the graph depends on. Had `samples` been
  the output of a build, xin would have built it first.
- `with xin.under(f"groups/{group}")` puts what's declared inside under a prefix. Each job is
  called `summary`, but their job ids are `groups/control/summary` and
  `groups/treated/summary`.
- In a Python builder's script, `{samples}` becomes a Python expression for the input's path,
  so `open({samples})` works. `{group!r}` puts in the group's name as a Python string. Note
  `"\\t"`: the t-string isn't raw this time, so the backslash is doubled.
- `xin.tree["groups/*/summary"]` selects nodes by job id, and `xin.export` makes them the
  export `groups`.

## Build the new export

A plain `xin build` still builds the `default` export, which is only `report`:

```console
$ xin build
…
cached    report  e3bb0fa8acea
--- graph done: ✔ 5 nodes in 0.4s; snapshot 511582ff
    results/: 1 entry
```

The summaries were declared, but nothing asked for them, so they weren't built. Name the
export:

```console
$ xin build groups
ingested  data/samples.tsv  8a4b51ab9065 (unchanged)
nix       tools/base  /nix/store/658yx7hcmhshn6ip6c9cgfxfj9fiy3zq-base (Pinned)
nix       nixpkgs/python3  /nix/store/cdaifv92znxy5ai4sawricjl0p5b9sgf-python3-3.13.11 (Resolved)
built     groups/control/summary  f15d53a8c7e3  0.1s
built     groups/treated/summary  20fa1979307b  0.0s
--- graph done: ✔ 5 nodes in 0.4s; snapshot fae8c6cf
    results-groups/: 2 entries
$ cat results-groups/groups/*/summary/summary.txt
control 2 5.05
treated 3 7.1
```

Each export has its own results directory: `results-<name>/`, laid out by job id
(or by the name you give a result: `count.export(name="counts")`).

To see the script as it ran, with `{samples}` filled in:

```console
$ xin job show groups/treated/summary --script
```

## Add a group

Add a line to `data/samples.tsv`:

```text
s6	placebo	4.4
```

and build the export again:

```console
$ xin build groups
ingested  data/samples.tsv  e58b63881626
…
built     groups/control/summary  f15d53a8c7e3  0.1s  (same output as before)
built     groups/treated/summary  20fa1979307b  0.1s  (same output as before)
built     groups/placebo/summary  aad6ba7aba4c  0.1s
--- graph done: ✔ 6 nodes in 0.4s; snapshot 04a194b6
    results-groups/: 3 entries
$ cat results-groups/groups/*/summary/summary.txt
control 2 5.05
placebo 1 4.4
treated 3 7.1
```

The program read the new table, found a third group and declared
`groups/placebo/summary`. The two other summaries ran again too: their input, the table,
changed. Their outputs didn't, though (`same output as before`), and anything that used
only them would have stayed cached.

## Build while you work

`xin watch` builds, then waits. Whenever you save `xinfile.py` or a file it ingests, it
builds again:

```console
$ xin watch groups
```

Change a weight, save, and watch the summaries update. Stop it with Ctrl-C.

The bottom row of the terminal says what xin does at the moment: how many jobs are done,
running, waiting for CPUs or for their inputs, and how much CPU and memory the build uses.
Press Enter to list the jobs running now, with how long each has run and, from earlier runs,
how long it is expected to (`1:02 of ~3:05`), `f` for the jobs that
failed, `x` to let the running jobs finish but start no new ones (`xin watch` then waits for
the next change, `xin build` ends; `x` again carries on), `q` in `xin watch` to finish this
version and then exit, and `?` for the keys.
If you save a program that doesn't run, `xin watch` shows the error and waits for the next
save. It even starts that way. If you save while the program still runs (say, while the
table it reads is being built), xin stops that run and starts the program again on what you
saved; jobs of the last version that are still running carry on until there is a new one.

## What you've learned

- A builder runs scripts in another language: `sh.builder(python3, "bin/python3")`.
- `async def main()` with `await xin.read_tsv(…)` lets the data shape the graph.
- `xin.under` prefixes job ids; `xin.tree[...]` selects jobs by pattern.
- An export is a named set of jobs: `xin build <name>` builds it into `results-<name>/`.

That's the core of xin. The [how-to guides](../../how-to/) cover the rest by task: tools
from Nix, downloads, big data that stays where it is, stores shared between projects, and
more. When you need more Python or R packages than nixpkgs offers in one version, look at
[xinkit](../../how-to/xinkit/): environments as PyPI, CRAN and Bioconductor had them on a
date.
