---
title: Publish the store behind your results
weight: 53
---

# Publish the store behind your results

For a paper, you want to hand over exactly what made your figures: the data, the tools, the
scripts, the logs, and nothing else from months of work. A pruned clone is a new store with
only what building some targets needs, as of your latest build:

```console
$ xin build figures
$ xin store pruned-clone ../paper-store figures
../paper-store: snapshot fda57a0a (cut from 04a194b6), 6 of 9 job(s), what figures needs
  6 object(s), 6.9 KiB; 31 Nix path(s); 3 execution record(s)
  2 of 3 lock pin(s), the ones these jobs used
```

Targets are what `xin build` takes: exports, job ids, patterns. Without any, it's what a plain
`xin build` builds. `--snap` picks an older build.

Every job the targets need must have a result in that build: a job that failed, was skipped
or wasn't part of it is an error, and nothing is written. So build the targets first.

## What's in it

- the results of those jobs and of everything they need, the data and the Nix tools included;
- their recipes, execution records and logs;
- one snapshot, cut down to those jobs, with the program and graph as they were, and a lock
  with only the pins those jobs used.

With the clone as a project's store (`.xin/store`) and the project's sources, `xin build
figures` builds nothing: it's all there. `xin snapshot link HEAD view` lays the results out.

## Referenced data

Data used through `xin.reference` isn't in your store, so it isn't in the clone either:
the clone lists where it was. To put it in:

```console
$ xin store pruned-clone ../paper-store figures --ingest-references
```

The data must still be what the build read; if it changed, build again first.

## A clone to check your results with

A pruned clone hands over the results. To let someone check that they reproduce, hand over the
claims instead, and leave the outputs out:

```console
$ xin store pruned-clone --leave-out builds ../check-store figures
```

It leaves out the outputs of build jobs and keeps everything else: the input data, the
downloads, the tools, the recipes, the logs, and for each result its hashes, down to every
file. With the clone as a project's store and the project's sources, `xin build figures` runs
every job again and compares each output with the result: `same output as before`, or a
`CONFLICT`, where the build stops. Afterwards `xin check report` lists every job it ran as
reproduced, and the store holds everything, like a full clone.

`--leave-out builds,fetches` leaves the downloads out too (`netbuilds` likewise): the build
downloads them again and checks each against its pin, so it also tells whether the sources
still serve what you used.

Large data you don't want to ship, say reads that are in a public archive, can be left out
too: `--leave-out builds,ingests,references`. The reviewer downloads the data, puts it where
your graph reads it, and runs `xin check --include ingests,references`: it reads the data,
compares it with what your build read (a file that differs is named), and then makes and
compares every job built from it. A plain `xin build` would build from other data without a
word, since it has nothing to compare it with.

A job whose runs already gave different outputs can't be left out: make it deterministic
first. Referenced data is a reference here too; `--ingest-references` puts it in.
