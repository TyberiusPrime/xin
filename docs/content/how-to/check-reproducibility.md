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
$ xin check --vary-cpu          # run as on another CPU: catches results that depend on it
$ xin check --cold              # run jobs with a prelude without their fork host
$ xin check --include fetches   # download again and compare with the pin
$ xin check --include ingests,references   # read your data again: is it still what the build read?
```

### Results that depend on the CPU

Numerical libraries choose their code by what the CPU can do, and the variants round differently.
The last bits of numpy's `log2`, `exp` or a matrix product aren't the same with and without
AVX-512, and Intel's MKL computes them differently on an AMD CPU. `--vary-cpu` shows the job
another CPU than yours, so you see this without a second machine:

```console
$ xin check --vary-cpu              # one level below this CPU
$ xin check --vary-cpu=x86-64-v2    # without AVX2 and FMA too: finds most
$ xin check --vary-cpu=zen3         # an AMD CPU (or `haswell`, `nehalem`: Intel)
```

A job that was reproduced on this CPU only is run again. `xin job diff <job> --conflict` says
which CPU gave which result. To make such a job give the same everywhere, either

- name the CPU it sees, on every machine:
  ```python
  sh.build("stats", script=t"…", cpu="haswell")
  ```
  Every library then chooses the code it has for that CPU: Intel's of 2013 (`haswell`), AMD's of
  2020 (`zen3`), or Intel's of 2008 (`nehalem`, without AVX2: slower, but more machines have what
  it needs). It is part of the recipe, so setting it runs the job again. The job runs only on
  machines that can show that CPU (see below), but its result can be used on any.
  `--vary-cpu` leaves such a job its CPU; or
- keep the bits that vary out of its output, by rounding the numbers just before writing them.
  That makes a difference rare, not impossible: two results that are almost equal
  can still lie on both sides of a rounding step; or
- have the libraries use the same code everywhere, with variables in the job's environment:
  `NPY_DISABLE_CPU_FEATURES` (numpy), `GLIBC_TUNABLES=glibc.cpu.hwcaps=…` (the C math library),
  `OPENBLAS_CORETYPE` (OpenBLAS). Each library has its own, and a job may need all of them.

Both `--vary-cpu` and `cpu=` need an x86-64 CPU that can hide what it is
(`grep cpuid_fault /proc/cpuinfo`), and can't show features yours doesn't have: `haswell` and `zen3`
need AVX2. A few instructions give other results on another vendor's CPU whatever a job is told
(approximate reciprocals such as `rcpps`). Only `xin check` on such a machine finds those.

How many CPUs a job gets can change its last bits too: `xin check --vary-cores` finds that.

### Results that depend on threads or directory order

A check runs a job again and compares, so it finds a race only if the race happens to go the other
way. It can't find a job that depends on the order files are listed in: that order is the same every
time on one disk. [Rewind VM](https://rewindvm.dev) looks for both on purpose. It runs a job in a
virtual machine that does the same every time, under many thread schedules and directory orders, and
names the step at which two runs part. It is a separate program, for x86-64 Linux with KVM; `xin job
image` writes a job the way it takes it:

```console
$ xin job image align/s07 /tmp/s07
/tmp/s07/rewind-check
$ /tmp/s07/rewind-check --dirents 4 --seeds 4
```

`rewind-check` passes its arguments on to `rewind check` and compares the outputs (this needs
Python 3.11 or later). Then look inside a run with `rewind shell`, `rewind gdb` or `rewind diff`.
Failed jobs work too, which helps with one that fails now and then.

- The outputs, and what the job writes to `/tmp`, are in the machine's memory: raise it with
  `--mem` (in MiB), and choose a job with small data.
- The machine has one CPU, on which the job's threads take turns; `--cpus` (of `xin job image`)
  says how many the job sees. If threads that wait in a loop stop it, try `--preempt`.
- Its CPU isn't yours, so its results can differ from the store's in the last bits. The runs are
  compared with each other only, and nothing is written to the store.
- The job runs as root, and its inputs are dated 1970, which is too early for zip files.
- A job with network (a netbuild) can't run there.

### Data and downloads

Data is read again every time you ask, from every file, since it can change at any time. A
difference isn't a conflict: put the data back, or build with the new data. `xin job diff
<ingest> --conflict` names the files that differ.
