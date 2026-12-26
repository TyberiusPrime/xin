---
title: Write a reusable library
weight: 20
---

# Write a reusable library

A library is a Python module with functions that declare jobs. Load it with `xin.use`, then
import it as usual:

```python
xin.use("lib/qc.py")        # a file or a package directory of the project
import qc
```

Editors find these modules through `.xin/py/`.

## Functions that declare jobs

```python
# lib/qc.py
import xin
from xin import Node

nixpkgs = xin.flake("nixpkgs", "github:NixOS/nixpkgs/<commit>")


def base() -> Node:
    return nixpkgs.expr("tools/base", "pkgs: pkgs.buildEnv { … }")


sh = xin.with_base(base)          # the function: it is called where a job is declared


def qc(reads: Node) -> Node:
    count = sh.build("count", script=t"wc -l < {reads} > n.txt")
    return sh.build("summary", script=t"cat {count}/n.txt > summary.txt")
```

The library pins its own nixpkgs and binds its own base: it works the same in every project.
A project that wants one nixpkgs for everything says `xin.project.follow("nixpkgs", …)`.

Declare everything in functions. A module's top level runs once, when it is imported, so what it
declared there would be the same for every use, out of reach of `under` (below). Only
`xinfile.py` declares at its top level; in a module it is an error:

```console
error: lib/qc.py declares tools/base while it is imported: put this in a function, …
```

`xin.flake` is only a pin, and fine there. So is `xin.use(xin.fetch(…))`, to load another library.
A builder with an interpreter holds a node, so it is made in a function too:

```python
def python() -> xin.Builder:
    return sh.builder(nixpkgs.pkg("python3"), "bin/python3")
```

## Use it more than once

Job ids must be unique, so each use goes under a prefix:

```python
for name in ["a", "b"]:
    reads = xin.ingest(f"raw/{name}", f"data/{name}.txt")
    with xin.under(f"qc/{name}"):
        qc.qc(reads)                  # qc/a/count, qc/a/summary, …
```

Inside `under`, every job id is below the prefix, and so are `xin.node(…)` and `xin.tree[…]`.

## Share tools and data

Offer them through functions:

```python
def samtools() -> Node:
    return nixpkgs.pkg("samtools", id="tools/samtools")
```

Every use gets it at its own place, `qc/a/tools/samtools` and `qc/b/tools/samtools`. That costs
nothing: the same recipe is built once, whatever its ids. `xin build` shows it as one line:

```console
nix       qc/a/tools/samtools  /nix/store/…-samtools-1.21 (Pinned)  (2 ids)
```

So two libraries can each have their own samtools without knowing of each other, and changing
it in one place leaves the others alone. In the same place, declaring the same id again
with the same arguments returns the same node; with other arguments it's an error that shows the
difference.

## Make a library fit

`under` also changes what is declared inside, whatever the library said:

```python
with xin.under("qc/a", base=base, cpus=4, replace={qc.samtools(): my_samtools}):
    qc.qc(reads)
```

It takes the options of `build` (but for `script` and `args`), `replace` (old node to new node)
and `export` (see below). A value may be a function of the old one:
`path=lambda old: [*old, pigz]`. The prefix is optional.

Only the jobs declared inside the block change, not everything below the prefix. An option a node
doesn't have is skipped: a file you ingest has no `cpus`. One that fits nothing inside is an
error, and so is a replacement of something nothing inside uses.

### The base

Every job needs a base. A library can leave it to whoever uses it, or bring a default:

```python
# leave it: the jobs name no base
def count(reads: Node) -> Node:
    return xin.build("count", script=t"wc -l < {reads} > n.txt")

# a default
sh = xin.with_base(base)              # base is a function, as above
def count(reads: Node) -> Node:
    return sh.build("count", script=t"wc -l < {reads} > n.txt")
```

`under(base=…)` gives the first one its base, and replaces the second one's. Without a base from
either side, the error names the job and the line that called the library:

```console
error: qc/a/count: no base: give base= (the environment with /bin/sh), …
```

Another base may lack a tool that the library's scripts expect. A library is safer to use with
other bases if it puts the tools it needs on `path=` and takes only the shell from the base.

## Change single jobs

`under` is for all jobs of one use. For some of them, name them by id or pattern:

```python
xin.tree["qc/*/count"].set(cpus=2)              # every match, also ones declared later
xin.node("qc/b/summary").set(memory="2G")       # one job
```

`set` takes the arguments of `build`. What you set replaces what the library gave, whole: after
`set(env={"X": "1"})` the job has only `X`. To change a part, give a function; it gets the old
value and returns the new one:

```python
count = xin.node("qc/a/count")
count.set(env=lambda old: old | {"X": "1"})             # one more variable
count.set(path=lambda old: [*old, pigz])                # one more tool
xin.tree["qc/**"].set(cpus=lambda old: (old or 1) * 2)  # None: the library didn't say
```

`env`, `inputs` and `path` are a dict or a list, empty if the job has none. What the script
itself brings in (`{reads}`) isn't in them: change that with `replace`, below.

If several change the same field, it doesn't matter who came first:

1. any change wins over what the job was declared with;
2. your `xinfile.py` wins over a library, and a library over the ones it uses, whether they say it
   with `under` or `set`. A module of your own that you load with `xin.use` counts as a library;
3. from the same place: a job named by its id wins over a pattern, a pattern over `under`, and an
   inner `under` over the one around it.

Two different values that are still equal in rank are an error naming both lines. Functions
don't compete: each gets what the one before returned. `xin job show` says which lines changed
a job:

```console
changed  cpus  xinfile.py:12
         env   qc.py:9, xinfile.py:14
```

### Use another tool, only here

`replace` makes jobs use one node wherever they used another: in the script, `args`, `path`,
`inputs` and `base`.

```python
old_samtools = nixpkgs_2019.pkg("samtools", id="tools/samtools-2019")

xin.tree["qc/a/**"].replace(qc.samtools(), old_samtools)   # the jobs below qc/a
xin.node("qc/b/count").replace(qc.samtools(), old_samtools)  # one job
xin.tree["**"].replace(qc.samtools(), old_samtools)        # everywhere
```

The old one is found by its recipe, not its id: `qc.samtools()` called here stands for every
samtools declared like it, `qc/a/tools/samtools` too. Naming it doesn't build it.

The jobs stay the same jobs, with the same ids, and run again with the other tool; what uses
their results sees the new ones. To keep both results, change a copy, as below.

Only the jobs that match change. If one of them has a shared environment on its `path` that
holds the old samtools too, that one stays, and a warning names it:

```console
warning: tools/samtools is replaced in 'qc/a/**', but still in a tool used there: qc/a/count → tools/env → tools/samtools. …
```

The new node may be made from the old one, such as a wrapper around it: it keeps using the old one.

### Keep the original, change a copy

`clone` copies jobs the library declared, whether or not it has a function for that. One job,
or everything under a prefix:

```python
count = xin.node("qc/a/count")
count.clone("count_old").replace(samtools, old_samtools)

xin.tree["qc/a/**"].clone("qc/a_old").replace(samtools, old_samtools)
# qc/a/count, qc/a/summary → qc/a_old/count, qc/a_old/summary
```

Copies of a group use each other: `qc/a_old/summary` reads `qc/a_old/count`. What they use from
outside the group, such as reads and tools, is shared and isn't built twice.

A copy starts as the job is at that line, with every `set` and `replace` made so far. After that
the two go their own ways. Clone after the jobs are declared, and `export` the copies you want
in `results/`.

### Which one?

| | changes | the job itself |
|---|---|---|
| `under` | fields and used nodes, as the next two, of all jobs declared inside | its id is below the prefix |
| `set` | a field of the job: its cpus, `env`, `path`, script | same id, runs again if its recipe changed |
| `replace` | one thing it uses, wherever it uses it: script, `path`, `inputs`, `base` | same id, runs again |
| `clone` | nothing | a second job with its own id |

## A library's exports

A library can export what it makes (`export="qc"`). Where it's used, the project decides
where those exports go:

```python
with xin.under("qc/a", export="qc_a"):          # everything it exports goes to qc_a
    qc.qc(reads)
with xin.under("qc/b", export={"default": "qc", "plots": False}):
    qc.qc(reads_b)
xin.unexport("default", xin.tree["qc/*/plot"])  # take out what you don't want
```

A result appears under its job id. Give it a name of its own, and you can rename the job without
moving the result:

```python
sh.build("count_v2", …).export(name="counts")   # results/counts; under "qc/a": results/qc/a/counts
```

To take in a whole project with its results rather than functions, see
[Combine several projects](../combine-projects/).

## A library from elsewhere

`xin.use` takes a node too: a library fetched like data, pinned in `xin.lock`. This is how
[xinkit](../xinkit/) is loaded:

```python
xin.use(xin.fetch("xinkit", git="https://github.com/TyberiusPrime/xinkit", rev="main"))
from xinkit import UV2Nix
```

## A library's own files

Paths are relative to the project's root, wherever they are written. A library that ships
files of its own (adapter sequences, a config, helper code) names them with `xin.here`,
relative to the file it is written in:

```python
# lib/qc.py
xin.use(xin.here("helper.py"), name="qc_helper")  # its own name: modules are global
import qc_helper


def trim(reads: Node) -> Node:
    adapters = xin.ingest(xin.here("adapters.fa"))   # the node lib/adapters.fa
    return sh.build("trim", script=t"cutadapt -a file:{adapters} {reads} > out.fq")
```

An ingested file keeps its name: a job sees `{adapters}` as `…/adapters.fa`, alone in its
directory, also in `inputs=`, `args=` and as `script=`. So a helper module for the job's own
Python is ingested and imported as itself:

```python
helper = xin.ingest(xin.here("helper.py"))
sh.build("plot", script=t"""
    PYTHONPATH=$(dirname {helper}) python -c 'import helper; helper.main()'
    """)
```

The same code works when the library comes from a node (`xin.use(xin.fetch(…))`): there
`xin.here("adapters.fa")` is a path in that node's output, and `xin.ingest` gives it as
`node / "adapters.fa"`, with no node of its own: the fetch pins it already. Such a path is
for scripts; it can't be exported, and `os.fspath` of it is an error.
