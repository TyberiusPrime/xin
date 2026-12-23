---
title: Check that results are reproducible
weight: 32
---

# Check that results are reproducible

A job should give the same output every time it runs on the same inputs. `xin check` runs
jobs again and compares:

```console
$ xin check                     # every job of the latest build
$ xin check figures 'align/*'   # only these jobs
$ xin check --deps figures      # these, and what they need
$ xin check --times 3           # until each result was reproduced three times
```

It starts with the jobs reproduced least, and one of each group of similar jobs before the
rest. On a terminal it has [the status line and keys](../../reference/ui/status-line/) of
`xin build`: Enter shows what runs, `f` what failed or differs, `x` finishes what runs and
stops. An interrupted check (`x`, Ctrl-C) goes on where it stopped. To bound it:

```console
$ xin check --budget 2h         # start no job after two hours
$ xin check --per-group 3       # at most three jobs per group
$ xin check --skip 'plots/*'
```

## How far it is

```console
$ xin check report              # per group: reproduced, unchecked, differing
```

## When a job gives something else

A different output is a *conflict*. The jobs that use that output wait until the job is made
deterministic; the rest of the graph goes on. See which files differ:

```console
$ xin job diff align/s07 --conflict
```

It lists the results the job's recipe gave (A, the accepted one, B, C, …) with the runs that
gave each (`xin job log align/s07 --run N` shows a run's log), then the files that differ from
A. With three or more results, it also lists the files that vary between them. `xin job diff
align/s07 --conflict B C` compares two of them.

Usual causes: timestamps written into files, an unseeded random number generator, output
whose order depends on threads, or file names listed in directory order. Fix the job (seed the
generator, sort the output, set the tool's option for reproducible output), and its new recipe
gets a new result.

## Catch more

```console
$ xin check --vary-cores        # run with another CPU count: catches results that depend on it
$ xin check --cold              # run jobs with a prelude without their fork host
$ xin check --include fetches   # download again and compare with the pin
$ xin check --include ingests,references   # read your data again: is it still what the build read?
```

Data is read again every time you ask, from every file, since it can change at any time. A
difference isn't a conflict: put the data back, or build with the new data. `xin job diff
<ingest> --conflict` names the files that differ.
