---
title: The status line
weight: 10
---

# The status line

While `xin build`, `xin watch` or `xin check` runs on a terminal, the bottom row says what is happening.
It is redrawn when something changes and once a second (all its times move together), and
everything else scrolls above it:

```text
✔25 ✘1+3 ∑40 │ ▸3 ↓5 ⋯2 ∘22 │ 4:10 · 0:03–1:58 │ cpu 7.3/16 mem 3.1 GiB
```

It is shown only when stdout is a terminal (and `TERM` isn't `dumb`). `--no-status` turns it
off.

The line is made of groups, always in the same order and separated by `│`:

```text
[messages] │ [where the nodes ended up] │ [what goes on now] │ [times] │ [CPU and memory]
```

The counts use marks, not words. `?` shows what each mark means, and Enter prints the same
groups spelled out (see [Keys](#keys)).

## Messages

These appear only when there is something to say, before the counts, because they change how
the counts read:

| Message | Meaning |
|---|---|
| `round 2 of 3` (bold) | `xin check --times`: the round being run. |
| `change seen: checking what changed`, `running xinfile.py` (bold) | `xin watch`: what the watcher is doing. |
| `x: finishing` (yellow) | After `x`: the running jobs finish, nothing new starts. |
| `q: then exit` (yellow) | `xin watch`, after `q`: xin exits once this version is done. |
| `xinfile.py failed` (yellow) | `xin watch`: the latest change didn't load. The counts are still those of the previous version, whose jobs keep running. |
| `extern: paper`, `extern: 2 jobs` | `xin watch`: a job's own watcher runs in its place, or starts once its inputs are there. |
| `✔ done`, `✘ done` | Everything has finished: green when nothing failed or was skipped. |
| `stopped (x)` | After `x`, once the running jobs have ended. |

## Where the nodes ended up: `✔25 ✘1+3 ∑40`

These count the nodes of the version being built now.

| Part | Meaning |
|---|---|
| `✔25` (green) | Nodes that finished well: built, found in a store, or cached. |
| `✘1` (red; dim at 0) | Nodes that failed. Press `f` for which. |
| `+3` (yellow) | Nodes skipped because an input failed. Only shown when there are any. |
| `‖2` (yellow) | Nodes held: a job whose own watcher runs in its place, an impure job without a result, and what needs either. Only shown when there are any. |
| `∑40` | All the nodes in the graph. |

## What goes on now: `▸3 ↓5 ⋯2 ∘22`

All four are always shown while something runs, so they stay in the same place.

| Part | Meaning |
|---|---|
| `▸3` | Running on this machine: builds, ingests, Nix evaluations. |
| `↓5` | Busy with the network: being looked up in the stores and remotes (is the result already there?), being downloaded from a remote, fetches (running or waiting for their server), netbuilds running. Enter shows how many of each. |
| `⋯2` | Ready, waiting for their share of the CPUs and memory budget. |
| `∘22` | Waiting for their inputs to be built. |
| `↯1` (dim) | `xin watch`: jobs of an older version, which a change replaced, being stopped. Only shown when there are any. |

## Times: `4:10 · 0:03–1:58`

| Part | Meaning |
|---|---|
| `4:10` | How long this build has run. In `xin watch` it starts again with each version. |
| `0:03–1:58` | How long the newest and the oldest running job have run. With one job running, one time. A growing first number says nothing new has started for a while; a large second one points to a job that runs for long. |

A job that `xin watch` carried over from an older version can have run longer than the
build.

## When it doesn't fit

The messages and the two groups of counts stay. If the times and the CPU and
memory figures don't both fit after them, they take turns, three seconds each. If it's still
too narrow, the messages are cut short with `…`, and then the line is cut at the edge.

## When nothing runs

```text
✔ done │ ✔40 ✘0 ∑40 │ 1:12 at 14:03:12 │ watching
stopped (x) │ ✔14 ✘1 ∑40 │ ▸0 ↓0 ⋯0 ∘25 │ 0:52 at 14:03:12
watching for changes
```

The time is how long the version took, and when it ended. The group of what goes on now is
left out when all of it is zero; after `x` it shows what never started. In `xin watch`,
`watching` takes the place of the CPU and memory figures.

## In `xin check`

The counts are those of the jobs being checked now, with the jobs they need. `f` lists the
jobs that failed and those whose run gave other outputs than their result (`differs from its
result`). After `x` or Ctrl-C, the jobs not checked stay unchecked, and the next `xin check`
takes them first.

## CPU and memory: `cpu 7.3/16 mem 3.1 GiB`

These are measured, not reserved. They cover xin and every job it runs, local jobs only:
the cgroup scope xin runs in. Jobs on fork hosts and remotes are not counted.

- **`cpu 7.3/16`**: over the last redraw interval, xin and its jobs kept 7.3 CPUs busy (what
  `top` would show as 730%). 16 is the number of CPUs builds may use: all of the CPUs xin
  may use, or `-j`/`--cores`. The first number can briefly go above the second, because xin's own
  work (hashing, copying into the store) is counted as well.
- **`mem 3.1 GiB`**: memory the scope uses now, including the page cache it causes
  (`memory.current`).

The CPU figure comes from the cgroup's own accounting (`usage_usec` in `cpu.stat`). It's the
same number `systemctl show -p CPUUsageNSec` gives for a unit, read directly from the file
instead of through systemd. Other processes on the machine are not included. A build that
shows `cpu 2.0/16` on a busy machine may be waiting for CPU time it can't get.

The part is missing when xin doesn't run in a delegated cgroup scope. The CPU figure appears
from the second redraw on: a rate needs two readings.

## Keys

With the status line, xin also reads keys from the terminal (when it is in the foreground). A
key acts as soon as it's pressed.

| Key | Does |
|---|---|
| Enter | Prints the status line's groups in words, then the jobs running now, each with how long it has run, longest first, and `▸` or `↓`. |
| `f` | Lists this version's jobs that failed. |
| `x` | Finishes the jobs running now and starts no new ones; then `xin build` and `xin check` end, `xin watch` waits for the next change. Press it again to carry on, unless the version has stopped already. |
| `e` | `xin watch` only: starts or ends a job's own watcher (its `watch=`) in place of the job. With several such jobs, it lists them, and the next key chooses one. See [Preview while you write](../../../how-to/own-watcher/). |
| `q` | `xin watch` only: finishes this version, then exits instead of waiting for the next change. With `x` on, exits once the running jobs end. Press it again to keep watching. |
| `?` or `h` | Shows these keys, and what the status line's marks mean. |
| Ctrl-C | Stops: running jobs are stopped cleanly. A second Ctrl-C kills them. |

Ctrl-Z and `fg` work as usual: the terminal gets its normal settings back while xin is
stopped, and the status line is gone until xin is in the foreground again.
