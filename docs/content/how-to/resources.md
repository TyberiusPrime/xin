---
title: Give jobs CPUs and memory
weight: 21
---

# Give jobs CPUs and memory

Each job runs with limits. By default it gets one CPU. Ask for more on the job:

```python
sh.build("align", script=t"…", cpus=8, memory="32G", timeout="2h")
sh.build("big", script=t"…", cpus="all")         # every CPU xin may use
sh.build("bench", script=t"…", cpus="exclusive") # and nothing else runs meanwhile
```

or on many jobs at once:

```python
xin.tree["align/*"].set(cpus=8, memory="32G")
```

Changing them never rebuilds anything. A job that runs out of memory is
killed and reported as such, not as a failing script. A job still running after its `timeout`
(counted from its start, not from when it was queued) is killed too, with every process it
started: `timed out after 2h (raise timeout=)`. Give one unit: `"90m"`, not `"1h30m"`. Without a
`timeout`, a job may run forever. A job that
hangs in a provable deadlock is killed after a few seconds, not at its timeout.

The job sees its CPU count in `XIN_CORES`, `OMP_NUM_THREADS`, `MKL_NUM_THREADS` and
`OPENBLAS_NUM_THREADS`. If a tool's result depends on the number of threads, make the number
part of the script instead (`--threads 8`), so that it's part of what the job computes.

## Limit the whole build

```console
$ xin build -j 16 --memory 64G
```

Without them, xin uses every CPU it may and up to 90% of the memory that's free when it starts.

## Estimates

xin learns how long jobs take and how much memory they use, and schedules with that. Jobs from
the same template are alike, so it estimates a new one from its siblings. When jobs share a
template but differ a lot (small and large samples), group them yourself:

```python
sh.build(f"align/{s}", script=t"…", group="align-large" if big(s) else "align-small")
```
