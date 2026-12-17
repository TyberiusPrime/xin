---
title: The status line
weight: 10
---

# The status line

While `xin build`, `xin watch` or `xin check` runs on a terminal, the bottom row says what is happening.
It is redrawn a few times a second, and everything else scrolls above it:

```text
⠹ 12/40 · 3 run · 2 queued · 22 blocked · 1 failed 0:42 │ cpu 7.3/16 mem 3.1 GiB
```

It is shown only when stdout is a terminal (and `TERM` isn't `dumb`). `--no-status` turns it
off.

## The spinner

`⠹` turns while anything runs, or while `xin watch` is doing something (loading the program,
checking what changed). `·` means nothing is going on.

## The job counts

These count the nodes of the version being built now. A count of zero is left out, except
`run`. The words are short so that the line fits a terminal; Enter prints the long form
(see [Keys](#keys)).

| Part | Meaning |
|---|---|
| `12/40` | Nodes finished (built, found in a store, or cached), of all the nodes in the graph. |
| `3 run` | Jobs running now. |
| `2 queued` | Jobs whose inputs are ready, waiting for their share of the CPUs and memory budget. |
| `1 lookup` | Jobs whose inputs are ready, being looked up in the stores and remotes: is their result already there, or must they run? |
| `1 dl` | Results being downloaded from a remote store. |
| `22 blocked` | Jobs whose inputs aren't built yet. |
| `1 stopping` | Jobs of an older version, which `xin watch` replaced after a change, being stopped. |
| `1 failed` (red) | Jobs that failed. Press `f` for which. |
| `0:42` | How long this build has run. |

After `x` (see [Keys](#keys)), the line starts with `x: finishing` in yellow and the counts
follow. Once the running jobs end it says `stopped (x): 14/40 done`.

When everything has finished, the counts are replaced by a summary: `✔ done: 40 nodes in
1m12s`, or `✘ done: 40 nodes (1 failed, 3 skipped) …`. `xin watch` adds `· watching`.

## In `xin watch`

What the watcher is doing comes first, in bold: `change seen: checking what changed`,
`running xinfile.py`. If the latest change made the program fail to load, `xinfile.py failed`
appears in yellow. The previous version's jobs keep running until a version loads.

## In `xin check`

The counts are those of the jobs being checked now, with the jobs they need. When each job is
run more than once (`--times`), the round comes first, in bold: `round 2 of 3`. `f` lists the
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
| Enter | Lists the jobs running now, each with how long it has run, longest first. |
| `f` | Lists this version's jobs that failed. |
| `x` | Finishes the jobs running now and starts no new ones; then `xin build` and `xin check` end, `xin watch` waits for the next change. |
| `?` or `h` | Shows these keys. |
| Ctrl-C | Stops: running jobs are stopped cleanly. A second Ctrl-C kills them. |

Ctrl-Z and `fg` work as usual: the terminal gets its normal settings back while xin is
stopped.
