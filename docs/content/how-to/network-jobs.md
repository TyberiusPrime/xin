---
title: Run a job that needs the network
weight: 14
---

# Run a job that needs the network

Builds have no network, ever. For what xin's fetchers can't do (another version control
system, a resolver that looks up versions, an API), use a *netbuild*:

```python
lock = sh.netbuild(
    "env/uv-lock",
    script=t"""
        cp {pyproject} pyproject.toml
        uv lock --exclude-newer 2025-10-30
    """,
    path=[uv],
)
```

It takes what `build` takes, except `outputs`: it has one output. It runs in the sandbox, with
the host's network, DNS, certificates and proxy variables.

## Name the server it downloads from

xin downloads from one server one file at a time (see [Download data](../download-data/)). A
netbuild that downloads from a server can take its turn with the fetches there:

```python
genome = sh.netbuild("ref/genome", script=t"wget https://data.example.org/genome.fa.gz", hosts="data.example.org")
```

`hosts` is a server or a list of them. Changing it never runs the netbuild again. Without it, a
netbuild runs whenever CPUs are free.

## How it's identified

A netbuild is identified by its output, not by what it computes. The first run pins its
output in `xin.lock`, for this recipe. Later builds use the pinned result without running it,
so the answer doesn't change because a server's did.

- Change the recipe (a new date, here) and it runs again. If the answer is the same, nothing
  downstream rebuilds.
- To ask again with the same recipe: `xin lock update env/uv-lock`. If a later run gives
  something other than the pin, it fails; updating the lock accepts the new output.
- To put the expected output into the graph, pass `oh="oh_…"` (from `xin lock list`).

## Replace a damaged result

When a server gave a netbuild damaged data (an error page in the middle of a download, say),
its pin holds the damaged output, and running it again may not help while the server is
broken. Repair the data yourself, as the netbuild should have made it, and adopt it.

What you adopt is a directory, like every netbuild's output (its script writes into it), with
the same names the netbuild gives its files: `/scratch/run7-repaired/run7.fq.gz`, not the file
on its own. `xin job show raw/run7` names the old output, to compare with.

```console
$ xin lock adopt raw/run7 /scratch/run7-repaired
raw/run7: pinned oh_9c1e… (was oh_47ad…) in xin.lock, copied into the store
$ xin build
$ xin store forget oh_47ad…
```

The data is copied into the store (a reflink where the file system can, which costs no space)
and becomes the netbuild's result and pin, without running it. The build uses it and builds
again what used the damaged output; `xin store forget` then frees the old one. Build right
after adopting: until a build uses it, `xin store gc` may remove it again.

`xin job log raw/run7` says the result was adopted, and from where. `xin check --include
netbuilds` still runs the netbuild and compares, so it tells you once the server gives the
same data again. If the program pins the netbuild (`oh=`), adopt writes no pin: set the `oh=`
it prints.

## Use a token or password

A netbuild can read secrets that are in neither the program nor the graph: see
[Use a token or password in a netbuild](../secrets/).

## Write netbuilds to be repeatable

Pin what you can in the recipe: a date, a version, a commit. A netbuild whose answer changes
from day to day fails on the day the pin is checked again, which is the point: it tells you.
