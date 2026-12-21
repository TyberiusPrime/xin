---
title: Snapshots and history
weight: 60
---

# Snapshots and history

## Every build is a snapshot

A snapshot records one build: the graph, the program and modules it came from, the lock before
and after, the targets, and for each job its state, input hash and outputs. It's a small
record, named by its own hash. If the project is under git or jj, it records the commit too.

So "which version of the pipeline made this figure?" always has an answer, and so does "what
changed since last week?": `xin snapshot diff` compares two builds job by job. Job ids make
that possible: they connect a job across versions even when everything about it changed.

## Keeping a snapshot isn't keeping its results

`xin watch` makes a snapshot on every save. Every snapshot keeps its results alive, so
`xin store gc` collects only what no snapshot has: you lose nothing by running it. To free
more, you choose what to give up. `xin store gc --trim` keeps the results of only some
snapshots, those in the *retention window*: HEAD, bookmarks, recent builds, and a thinning
sample of older days (the first and the median build of each day with changes). The others
keep their recipes, graph and lock: they're small, and enough to rebuild anything. `xin store
gc --prune` forgets the snapshots outside the window altogether.

A snapshot that keeps its results keeps everything it was built from, intermediates
included, so going back to it is quick. What an output refers to (a script naming its
interpreter, a link into another output), xin finds as Nix does, by looking for hashes of
other outputs in it, and keeps it with the output.

The window is measured in days *with changes*, not calendar days: a project you leave for
three months still has its last state when you come back.

Garbage collection runs only when you ask. Data you ingested that nothing uses is deleted
only while its source still holds it; if the source has changed, the store's copy may be the
only one, so it stays unless you say so.

## Bookmarks

A bookmark is a name for a snapshot, like a git tag. It keeps that snapshot's results
alive and lays them out in `results@<name>/`. Bookmark what you submitted, what you
showed at a meeting, what a figure in a draft was made from.

## Going back

An old snapshot's results can be laid out again (`xin snapshot link`), and an old version
of the whole project checked out as a working directory over the same store
(`xin snapshot clone`). Anything still in the store costs nothing; anything collected is
rebuilt from the recipes.
