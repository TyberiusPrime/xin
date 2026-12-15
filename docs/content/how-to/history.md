---
title: Compare builds and go back to old results
weight: 40
---

# Compare builds and go back to old results

Every `xin build` (and every version `xin watch` builds) is a snapshot. Name one with `HEAD`
(the latest), `HEAD~n` (n builds back), a bookmark, or the first digits of its hash.

## What happened

```console
$ xin snapshot list                 # every build, the newest last
$ xin snapshot show HEAD~2          # its jobs, their states and outputs
$ xin snapshot diff HEAD~3          # what changed between HEAD~3 and HEAD, by job
$ xin snapshot diff first-try HEAD~1
$ xin job history align/s07         # one job over all snapshots; * marks a new output
```

`diff` tells "outputs changed" from "recipe changed, same outputs": a change that stopped
there.

## The program a result came from

A snapshot keeps the graph and the sources it was made from:

```console
$ xin snapshot show HEAD~2 --graph
$ xin snapshot show HEAD~2 --source xinfile.py
```

If the project is in git or jj, the snapshot also records the commit (and whether there were
uncommitted changes).

## Keep a state

```console
$ xin snapshot bookmark submitted         # HEAD, named
$ xin snapshot bookmark draft HEAD~4
$ xin snapshot bookmark                   # list them
```

A bookmark's results are linked into `xin-results@<name>/`, and the garbage collector keeps
them.

## Look at old results

```console
$ xin snapshot link HEAD~5 old-results
```

lays out that build's results as its `xin-results/` was. That directory is not protected:
`xin store gc` may collect what it points to. Bookmark the snapshot if you want to keep it.

## Work on an old version

```console
$ xin snapshot clone submitted ../revision
```

makes a new working directory with that snapshot's sources, graph, lock and ingested data,
over the same store: everything already built is there. It has its own history, starting at
the snapshot. Build there, change things, and delete it with `rm -rf` when you're done.

## How long old results are kept

Snapshots stay until `xin store prune` forgets them, but `xin store gc` keeps the outputs of only some: HEAD, bookmarks,
today's builds, all of the last earlier day with changes, and the first and the median build
of each earlier day with changes, for 30 such days (`--days`). An older snapshot's results can
always be rebuilt: its recipes are kept. Of a kept snapshot other than HEAD or a bookmark,
only the results themselves stay, not the intermediates that made them. See [Free disk space](../free-space/).
