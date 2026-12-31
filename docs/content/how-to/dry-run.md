---
title: See what a build would do
weight: 49
---

# See what a build would do

`xin build -n` says what `xin build` would do, without doing it: what is here already, what
it would glue in from which [shared store](../shared-store/), what it would download from
which [cache server](../cache-server/), and what would run. It runs nothing and writes
nothing, not even the project store or `xin.lock`. It fences itself off from writing first
(Linux's Landlock), so not even a bug in xin could; on a kernel without Landlock it says so.

```console
$ xin build -n
glue      align/s1  from store lab
download  index  from remote lab-server, 2.1 GiB
run       align/s2  (took 14m05s before)
--- xin build would (nothing was done):
    have 12 nodes here
    glue 3 objects from store lab
    download 4 objects, 2.3 GiB, from remote lab-server
    run 1 job (they took 14m05s before, in all)
    only then know the rest: 2 nodes wait for those
```

It takes the targets `xin build` takes: `xin build -n report` for one export.

## Why it can't say everything

A job's results are found by its recipe, and its recipe holds its inputs' results. So once a
job has to run, what comes after it is unknown until it ran: it might give what it gave
before, and everything after it is found, or something new. The last line counts those
nodes. Everything before them is certain: it is exactly what `xin build` would find.

## What it reads

It reads the graph `xin eval` wrote (`xin.json`), and doesn't run `xinfile.py`: running the
program can build (`await xin.read…`). If the program changed after `xin.json` was written,
it says so; run `xin eval` first.

Sources are hashed (only files that changed since the last build are read). Remotes are
asked what they have; nothing is downloaded. A Nix node counts as known if it is pinned in
`xin.lock`; a fetch if it is pinned and some store or remote has its content.

## In scripts

The exit code says whether the export is up to date:

| code | meaning |
|---|---|
| 0 | nothing to do: everything is here |
| 1 | something would fail, or is blocked by a conflict |
| 2 | something would be done (glued, downloaded, ingested, run, fetched) |
| 3 | nothing to do but for [impure jobs](../impure-jobs/) that wait for their result |

The codes of the other commands are in the [reference](../../reference/project/#exit-codes).

`-q` leaves out the per-node lines.
